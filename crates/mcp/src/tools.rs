use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use pacific_doc::{SessionCommandPayload, TranscriptWindow};
use pacific_proto::delegation::current_tool_name;
use pacific_proto::{
    AccessMode, Thread, ThreadConfig, HarnessId, ReasoningLevel, RunRequest, SandboxLevel, Session, SessionStatus,
    Space, UserInputAnswer,
};

use crate::transcript::{RenderOptions, RenderedMessage, render_entries};
use crate::pacific::{Delegation, HarnessInfo, TranscriptFollow, TurnOutcome, Pacific, session_for, short};

mod commands;
mod artifacts;
mod delegation;
mod mcp_servers;
mod meta_harness;
pub(crate) use meta_harness::CODEMODE_SDK_TYPES;
mod plugins;
mod speaking;
mod themes;
pub use plugins::ListedTool;
pub(crate) use plugins::is_plugin_tool_name;

const MAX_BATCH: usize = 32;
const CLOUD_HARNESSES: &[HarnessId] = &[
    HarnessId::ClaudeCode,
    HarnessId::Codex,
    HarnessId::Cursor,
    HarnessId::Devin,
    HarnessId::Grok,
    HarnessId::Hermes,
    HarnessId::Fx,
    HarnessId::Pi,
    HarnessId::Opencode,
    HarnessId::Antigravity,
    HarnessId::Muse,
];
const DEFAULT_WAIT: Duration = Duration::from_secs(600);
const ONLINE_SECS: i64 = 70;
const MAX_WAIT: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
}

pub enum ToolOutcome {
    Value(Value),
    Raw(crate::pool::PooledCallResult),
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuthenticatedToolDispatch {
    pub server: String,
    pub tool: String,
    pub badge: Option<Value>,
    pub from_cli: bool,
    pub peer_pid: Option<u32>,
    pub grant_id: Option<u64>,
    pub exec_doc_id: Option<String>,
    pub execution_key: Option<String>,
}

pub type ToolDispatchObserver = Arc<dyn Fn(&str, AuthenticatedToolDispatch) + Send + Sync>;

pub type BlockingWaitObserver = Arc<dyn Fn(&str, u64, bool) + Send + Sync>;

static NEXT_WAIT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

struct BlockingWaitGuard {
    observer: Option<BlockingWaitObserver>,
    thread_id: String,
    wait_id: u64,
}

impl Drop for BlockingWaitGuard {
    fn drop(&mut self) {
        if let Some(obs) = &self.observer {
            obs(&self.thread_id, self.wait_id, false);
        }
    }
}

pub(crate) fn enrich_tool_schema(mut tool_json: Value) -> Value {
    if tool_json.get("name").and_then(Value::as_str) == Some(SHOW_VISUAL)
        && let Some(obj) = tool_json.as_object_mut()
    {
        obj.insert("guide".into(), Value::String(SHOW_VISUAL_GUIDE.to_owned()));
    }
    tool_json
}

pub struct Tools {
    pacific: Arc<Pacific>,
    pool: Option<Arc<dyn crate::pool::ExternalMcpPool>>,
    revocation: std::sync::OnceLock<Arc<crate::pool::GrantRevocation>>,
    grant_id: std::sync::OnceLock<u64>,
    exec_target: std::sync::OnceLock<(String, String)>,
    dispatch_gates: std::sync::OnceLock<(Arc<std::sync::Mutex<bool>>, Arc<std::sync::Mutex<bool>>)>,
    wait_observer: Option<BlockingWaitObserver>,
    dispatch_observer: Option<ToolDispatchObserver>,
    pending_turns: tokio::sync::Mutex<HashMap<String, Arc<PendingTurn>>>,
    plugins: plugins::PluginState,
    command_state: commands::CommandState,
    doom_loop: std::sync::Mutex<crate::hygiene::ToolDoomLoopGuard>,
    blobs_dir: Option<std::path::PathBuf>,
}

fn in_the_old_words(value: Value) -> Value {
    match value {
        Value::Object(fields) => fields
            .into_iter()
            .map(|(key, value)| {
                let key = match key.as_str() {
                    "thread" => "chat".to_owned(),
                    "threads" => "chats".to_owned(),
                    "threadId" => "chatId".to_owned(),
                    "parentThreadId" => "parentChatId".to_owned(),
                    _ => key,
                };
                (key, in_the_old_words(value))
            })
            .collect(),
        Value::Array(items) => items.into_iter().map(in_the_old_words).collect(),
        value => value,
    }
}

fn thread_key_schema(extra: Value) -> Value {
    let mut properties = json!({
        "thread": {
            "type": "string",
            "description": "Thread id, unique id prefix, or exact title."
        }
    });
    if let (Some(base), Some(more)) = (properties.as_object_mut(), extra.as_object()) {
        for (k, v) in more {
            base.insert(k.clone(), v.clone());
        }
    }
    json!({ "type": "object", "properties": properties, "required": ["thread"] })
}

const DEVICE_STATS: &str = "device_stats";

fn device_schema() -> Value {
    json!({ "type": "string", "description": "Host device id or exact name. Omit for the local engine." })
}

fn catalog() -> Vec<ToolDef> {
    let mut tools = vec![
        ToolDef {
            name: "whoami",
            description: "Which thread and device this server speaks for, plus the engine's workspace mode. Call this first when you need to know your own thread id.",
            input_schema: json!({ "type": "object", "properties": {} }),
        },
        ToolDef {
            name: "list_devices",
            description: "Devices in this workspace (the local engine's device is flagged). Threads and projects are hosted on a device. `online`: seen in the last 70 s (always true for this one); run_command reaches any online device.",
            input_schema: json!({ "type": "object", "properties": {} }),
        },
        ToolDef {
            name: DEVICE_STATS,
            description: "One device's machine stats, asked live of that device (local when omitted): OS (name, version, kernel, architecture), CPU (model, physical and logical cores), memory (total and available bytes), storage (the volumes holding Pacific's data and the home folder, plus every local volume: mount point, filesystem, total/available/used bytes), GPU names where the platform says them cheaply, uptime, load average (Unix), battery, and the Pacific engine version. Any field is null when that machine can't say. Another device answers within about 5 s, or the error says it's offline (with when it was last seen) or its Pacific is too old. Reports are cached for 5 s.",
            input_schema: json!({ "type": "object", "properties": { "device": device_schema() } }),
        },
        ToolDef {
            name: "list_projects",
            description: "Projects: folders on specific devices. Filter by device (id or name); omit for all projects. Use ids when names or paths repeat.",
            input_schema: json!({ "type": "object", "properties": { "device": device_schema() } }),
        },
        ToolDef {
            name: "list_harnesses",
            description: "Agent harnesses (claude-code, codex, cursor, …) on the chosen device (local when omitted). `connected` = installed, enabled and not known to be signed out: those are the providers you can delegate to, whichever provider you are. `signedIn` is null when the login state is unknown.",
            input_schema: json!({ "type": "object", "properties": { "device": device_schema() } }),
        },
        ToolDef {
            name: "list_models",
            description: "Models a harness offers on the chosen device (local engine when omitted). Model ids are harness-specific strings; pass one to create_thread.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "harness": { "type": "string", "description": "Harness id, e.g. claude-code or codex." },
                    "device": device_schema()
                },
                "required": ["harness"]
            }),
        },
        ToolDef {
            name: "list_threads",
            description: "Threads with project, device, harness/model, sidebar status, and last activity. Status is working, waiting (its turn ended into waiting on work that wakes it: waitingOn says what), awaitingInput (needs input), completed (unseen result), errored, or idle. statusStale marks expired live reports; terminalActivity explains OSC 7501 reports. sessionStatus is native execution state. Newest activity first.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "project": { "type": "string", "description": "Only threads in this project (id, path, or name)." },
                    "device": { "type": "string", "description": "Only threads hosted on this device (id or name)." },
                    "include_archived": { "type": "boolean", "default": false },
                    "parent": { "type": "string", "description": "Only threads created by this thread (id, prefix, or title) — e.g. your own id to list the threads you spawned." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "default": 50 }
                }
            }),
        },
        ToolDef {
            name: "get_thread",
            description: "One thread's metadata, live status, and any question its agent is currently blocked on.",
            input_schema: thread_key_schema(json!({})),
        },
        ToolDef {
            name: "create_thread",
            description: "Create a child thread (kind subagent, default with parent/origin), side thread (kind side), or standalone thread (kind standalone). Subagents nest up to the tree's depth limit (default 3) and report vertically. Supports isolation (shared|worktree|cloud), stacked_on, draft, labels, and wake.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["subagent", "side", "standalone"] },
                    "project": { "type": "string" },
                    "device": { "type": "string" },
                    "parent": { "type": "string" },
                    "harness": { "type": "string" },
                    "model": { "type": "string" },
                    "reasoning": { "type": "string" },
                    "sandbox": { "type": "string", "enum": ["read-only", "workspace-write", "danger-full-access"], "default": "workspace-write" },
                    "access": { "type": "string", "enum": ["supervised", "auto-accept-edits", "auto", "full-access"] },
                    "plan": { "type": "boolean", "default": false },
                    "title": { "type": "string" },
                    "branch": { "type": "string" },
                    "cwd": { "type": "string" },
                    "cloud": { "type": "boolean", "default": false },
                    "placement": { "type": "string", "enum": ["shared", "fresh"], "description": "When cloud is true: 'shared' reuses the parent Cloud VM ($0 extra compute, sees uncommitted files); 'fresh' provisions a dedicated Cloud VM." },
                    "isolation": { "type": "string", "enum": ["shared", "worktree", "cloud"] },
                    "stacked_on": { "type": "string" },
                    "draft": { "type": "boolean", "default": false },
                    "labels": { "type": "array", "items": { "type": "string" } },
                    "wake": { "type": "string", "enum": ["each", "any", "all", "tree"] },
                    "prompt": { "type": "string" },
                    "wait": { "type": "boolean", "default": false },
                    "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 3600, "default": 600 }
                }
            }),
        },
        ToolDef {
            name: "read_thread",
            description: "Read a thread's transcript (supports compact, slice, search, and extract modes).",
            input_schema: thread_key_schema(json!({
                "limit": { "type": "integer", "minimum": 1, "maximum": 500, "default": 40 },
                "offset": { "type": "integer", "minimum": 0, "default": 0 },
                "include_reasoning": { "type": "boolean", "default": false },
                "include_tools": { "type": "boolean", "default": true },
                "mode": { "type": "string", "enum": ["compact", "slice", "search", "extract"] },
                "question": { "type": "string" },
                "start": { "type": "integer", "minimum": 0 },
                "role_glob": { "type": "string" },
                "pattern": { "type": "string" },
                "max_chars_per_message": { "type": "integer", "minimum": 1 }
            })),
        },
        ToolDef {
            name: "send_message",
            description: "Send a message to a thread. Supports mode (auto|run|steer|queue), delivery (steer|followup|inject), no_reply, and urgent.",
            input_schema: thread_key_schema(json!({
                "text": { "type": "string" },
                "mode": { "type": "string", "enum": ["auto", "run", "steer", "queue"], "default": "auto" },
                "delivery": { "type": "string", "enum": ["steer", "followup", "inject"] },
                "no_reply": { "type": "boolean", "default": false },
                "urgent": { "type": "boolean", "default": false },
                "wait": { "type": "boolean", "default": false },
                "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 3600, "default": 600 }
            })),
        },
        ToolDef {
            name: "wait_for_turn",
            description: "Wait for completed, awaitingInput, interrupted, errored, or timedOut. Native pendingInput can be answered with respond_to_input; terminalActivity input must be handled in its terminal. Stale/offline activity is not completion. Returns assistant replies when available.",
            input_schema: thread_key_schema(json!({
                "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 3600, "default": 600 }
            })),
        },
        ToolDef {
            name: "interrupt_thread",
            description: "Stop the thread's running turn.",
            input_schema: thread_key_schema(json!({})),
        },
        ToolDef {
            name: "respond_to_input",
            description: "Answer a question the thread's agent is blocked on (see get_thread / wait_for_turn pendingInput). Labels are the option strings, or free text for open questions.",
            input_schema: thread_key_schema(json!({
                "request_id": { "type": "string", "description": "The pending request id. Defaults to the thread's current pending question." },
                "answers": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "question_id": { "type": "string" },
                            "labels": { "type": "array", "items": { "type": "string" } }
                        },
                        "required": ["question_id", "labels"]
                    }
                }
            })),
        },
        ToolDef {
            name: "archive_thread",
            description: "Archive a thread (hide it from the active sidebar list); pass archived=false to restore. Use it to tidy up threads you created.",
            input_schema: thread_key_schema(json!({
                "archived": { "type": "boolean", "default": true }
            })),
        },
        ToolDef {
            name: "move_thread",
            description: "Move a chat between this device and Cloud (or another device), transferring git commits, staged/unstaged/untracked changes, and conversation context in place. Must be initiated from a desktop or mobile client; Cloud machines reject initiating moves directly.",
            input_schema: thread_key_schema(json!({
                "target": { "type": "string", "description": "Destination: 'cloud', 'local', or a device id/exact name." },
                "stop_active_turn": { "type": "boolean", "default": false, "description": "Interrupt an active turn on the source host before moving." }
            })),
        },
        ToolDef {
            name: "read_terminal",
            description: "Read the rendered screen buffer (and recent scrollback lines) from an open terminal session.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "terminal_id": { "type": "string", "description": "Specific terminal id to read." },
                    "thread_id": { "type": "string", "description": "Thread id whose most recently active open terminal should be read." },
                    "lines": { "type": "integer", "minimum": 1, "maximum": 500, "default": 120, "description": "Maximum number of trailing lines to return (default 120, max 500)." }
                }
            }),
        },
    ];
    for (name, single, description) in [
        (
            "create_threads",
            "create_thread",
            "Create multiple threads concurrently: subagents of your thread by default, or side/standalone threads (kind per request, as create_thread). Put each thread's prompt in its request to start all work together. Prefer this for parallel delegation, including harnesses that execute tool calls sequentially. Each request has create_thread arguments; wait defaults to false. Results preserve request order and include per-request errors; successful requests are not rolled back.",
        ),
        (
            "send_messages",
            "send_message",
            "Send messages to multiple independent threads concurrently. Prefer this to delegate parallel work to existing threads. Each request has send_message arguments; wait defaults to false. If wait=true, requests still run concurrently. Results preserve request order and include per-request errors; successful sends are not rolled back. Do not include dependent messages to the same thread.",
        ),
    ] {
        let mut item_schema = tools
            .iter()
            .find(|tool| tool.name == single)
            .unwrap()
            .input_schema
            .clone();
        if let Some(props) = item_schema
            .get_mut("properties")
            .and_then(Value::as_object_mut)
        {
            for prop in props.values_mut() {
                if let Some(obj) = prop.as_object_mut() {
                    obj.remove("description");
                }
            }
        }
        tools.push(ToolDef {
            name, description,
            input_schema: json!({
                "type": "object",
                "properties": {"requests": {"type": "array", "minItems": 1, "maxItems": MAX_BATCH, "items": item_schema}},
                "required": ["requests"],
            }),
        });
    }
    tools.push(ToolDef {
        name: SHOW_VISUAL,
        description: SHOW_VISUAL_DESCRIPTION,
        input_schema: json!({
            "type": "object",
            "properties": {
                "guide": {
                    "type": "boolean",
                    "description": "Pass true on first use to return the full Luau UI, chart, canvas, 3D scene, shader, and theme-token API guide (script/title not needed)."
                },
                "script": {
                    "type": "string",
                    "description": "Luau visual script ending with `return function() return ui.column { ... } end`."
                },
                "title": { "type": "string", "description": "Short name for the visual." },
                "assets": {
                    "type": "object",
                    "additionalProperties": { "type": "string" },
                    "description": "Optional asset map (name -> local path): glTF (.glb/.gltf), PNG/JPEG/WebP, Radiance .hdr; max 16 files, 8 MB each, 10 MB total."
                }
            }
        }),
    });
    tools.push(ToolDef {
        name: SHOW_IMAGE,
        description: SHOW_IMAGE_DESCRIPTION,
        input_schema: json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "The image file on this machine, absolute or relative to your working directory."
                }
            },
            "required": ["path"]
        }),
    });
    tools.push(ToolDef {
        name: WAIT_ON_BACKGROUND,
        description: WAIT_ON_BACKGROUND_DESCRIPTION,
        input_schema: json!({
            "type": "object",
            "properties": {
                "task_ids": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "maxItems": 20,
                    "description": "The background tasks' ids, as your tools reported them."
                },
                "waiting": {
                    "type": "boolean",
                    "description": "false takes the marks back. Default true."
                }
            },
            "required": ["task_ids"]
        }),
    });
    tools.extend(plugins::catalog());
    tools.extend(themes::catalog());
    tools.extend(commands::catalog());
    tools.extend(mcp_servers::catalog());
    tools.extend(meta_harness::catalog());
    tools.push(meta_harness::pacific_exec_def());
    tools
}

pub const PACIFIC_DISCOVER: &str = "pacific_discover";
pub const PACIFIC_CALL: &str = "pacific_call";
pub const PACIFIC_EXEC: &str = meta_harness::PACIFIC_EXEC;

fn compact_bridge_catalog() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: PACIFIC_DISCOVER,
            description: "Discover Pacific tools (threads, devices, commands, visuals, themes, plugins, board, artifacts, discovery, verification) or external MCP tools (BM25 + fuzzy search) with compact TS signatures, or fetch full inputSchema via `tool` (plus `server` for external MCP).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["pacific", "mcp"] },
                    "server": { "type": "string" },
                    "search": { "type": "string" },
                    "tool": { "type": "string" },
                    "refresh": { "type": "boolean" }
                }
            }),
        },
        ToolDef {
            name: PACIFIC_CALL,
            description: "Call a Pacific tool or external MCP server tool. Use `pacific_discover` if unsure of parameters.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "kind": { "type": "string", "enum": ["pacific", "mcp"] },
                    "server": { "type": "string" },
                    "tool": { "type": "string" },
                    "arguments": { "type": "object" }
                },
                "required": ["tool"]
            }),
        },
        meta_harness::pacific_exec_def(),
    ]
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PacificDiscoverArgs {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    server: Option<String>,
    #[serde(default)]
    search: Option<String>,
    #[serde(default)]
    tool: Option<String>,
    #[serde(default)]
    refresh: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PacificCallArgs {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    server: Option<String>,
    tool: String,
    #[serde(default)]
    arguments: Value,
}

const SHOW_VISUAL: &str = "show_visual";

const SHOW_IMAGE: &str = "show_image";

const WAIT_ON_BACKGROUND: &str = "wait_on_background";

const WAIT_ON_BACKGROUND_DESCRIPTION: &str = "\
Say that you'll wait on background work you started, so this thread reads as waiting (not finished) \
after your turn ends, until that work ends and you're woken to carry on. Pass the ids your tools \
gave the background tasks (a background command says the id it runs under). Use it for work you'll \
come back to: a test run, a build, a long check. Never for something you leave running on purpose \
(a dev server, a file watcher): nothing is coming, and the thread would look busy. Background agents \
you started are waited on already. `waiting: false` takes a mark back. It doesn't stop or change \
the work. Refused where your runtime doesn't wake you when background work ends: wait for the work \
inside your turn instead.";

const SHOW_IMAGE_DESCRIPTION: &str = "\
Show an image file (a screenshot, a rendered chart or diagram, a photo) inline in this thread, above \
your final text reply; call it before writing that reply, once per image, in the order they should \
appear. PNG, JPEG, WebP, or GIF, at most 10 MB and 4096 pixels on a side. Pacific copies the file \
into the thread, so it stays visible after the file changes or is deleted. The reader \
already sees the image, so the reply should not announce or describe it: add only what the image \
doesn't show.";

const SHOW_VISUAL_DESCRIPTION: &str = "\
Show an interactive Luau visual (chart, table, dashboard, diagram, 2D canvas, 3D scene, or GPU shader) \
inline in this thread above your final reply; call before writing that reply and don't restate it there. \
For a plain image file use show_image. Call with `guide: true` (or run `pacific tool schema show_visual`) \
on first use to read the full Luau API, theme tokens, and style rules; otherwise pass `script` and `title`.";

pub(crate) const SHOW_VISUAL_GUIDE: &str = "\
Show an interactive visual (chart, table, dashboard, diagram, simulation, 3D view) inline in this \
thread, above your final text reply; call it before writing that reply. Use it when a visual says more \
than prose. The reader already sees it, so the reply should not announce, locate, or restate it: add \
only what the visual doesn't say. To show an image file as it is (a screenshot, a photo), use \
show_image instead.\n\
\n\
A visual is a Luau script (Lua 5.1 plus `+=`, `continue`, and `if` expressions). Pacific runs it in a \
sandbox (no I/O or network; math.random is seeded, so data is the same on every render) and renders \
what it returns with Pacific's own native interface. Build data and state at the top level, then return \
a view function. Pacific calls the view again after every handler, so handlers just assign to state:\n\
\n\
local s = ui.state { metric = \"p95\" }\n\
local data = { { region = \"us-east\", p95 = 182, p99 = 240 }, { region = \"eu-west\", p95 = 140, p99 = 210 } }\n\
return function()\n\
  return ui.column { gap = 16,\n\
    ui.text { \"Latency by region\", size = \"lg\", weight = 600 },\n\
    ui.tabs { options = { \"p95\", \"p99\" }, value = s.metric, on_change = function(v) s.metric = v end },\n\
    ui.chart { type = \"bar\", height = 220, unit = \"ms\",\n\
      x = ui.map(data, function(d) return d.region end),\n\
      series = { { name = s.metric, values = ui.map(data, function(d) return d[s.metric] end) } } },\n\
  }\n\
end\n\
\n\
Pacific runs the script before showing it (setup, render, every draw, and each tab, toggle, slider, and \
button once) and returns the first error with its line; fix it and call again.\n\
\n\
Nodes are props tables: children are the array part, strings are plain text, nil and false children \
are skipped, and lists of nodes flatten (so ui.map results can be children). Unknown props are errors.\n\
- ui.column { gap = 8, align = \"start|center|end\", ... }, ui.row { gap = 12, align, justify = \
\"start|center|end|between\", wrap = true, ... }, ui.grid { columns = 3, gap = 16, ... }. Any node \
takes width = px or grow = true inside a row (sliders, charts, tables, canvases, and scenes fill a \
row's spare width by default), and key = \"name\" to keep its hover or camera when the tree changes \
shape. A row or column with on_click = function() end is clickable; hover = true gives \
it the hover wash.\n\
- ui.text { \"plain \", ui.span { \"bold\", weight = 600, color = \"accent\", mono = true }, size = \
\"xs|sm|body|lg|xl|2xl\", weight = 400-700, color, mono, italic, align, truncate }, or ui.text \"string\".\n\
- ui.stat { value = \"182 ms\", label = \"p95 latency\", delta = \"-12%\", tone = \"success\" }: a headline \
figure over a muted label; tone colors the delta.\n\
- ui.table { columns = { \"Region\", { label = \"p95\", align = \"end\" } }, rows = { { \"us-east\", 182 }, \
... } }: laid out like a markdown table (bold header, hairline row rules), numbers right-aligned; cells \
are strings, numbers, or nodes.\n\
- ui.chart { type = \"bar|line|area|scatter\", height = 220, x = { labels }, series = { { name, values = \
{ ... }, color } }, stacked, horizontal (bar), min, max, unit = \"ms\", prefix = \"$\", decimals, legend }. \
Scatter series take points = { { x, y }, ... } (x_unit, x_decimals). Axes, gridlines, the legend, and a \
hover readout are built in.\n\
- ui.rule {} is a hairline divider; ui.space { size = 16 }; ui.link { label, url = \"https://...\" } \
opens like a thread link.\n\
- Controls: ui.tabs { options = { ... }, value, on_change = function(option) end }, ui.toggle { label, \
value = bool, on_change = function(on) end }, ui.slider { label, value, min, max, step, unit, on_change \
= function(n) end }, ui.button { label, on_click = function() end, primary = bool }.\n\
- ui.canvas { height = 240, draw = function(g, w, h, t) ... end, animate = bool, on_click = \
function(x, y) end }: 2D drawing in pixels, origin top-left, w = the reply column's width. \
g:line(x1, y1, x2, y2, { color, width, dash }), g:polyline(pts, { color, width }), g:polygon(pts, \
{ fill, stroke, width }), g:rect(x, y, w, h, { fill, stroke, radius }), g:circle(x, y, r, { fill, \
stroke }), g:arc(x, y, r, a0, a1, { color } or { fill, inner = radius } for pie and donut sectors; \
radians clockwise from 3 o'clock), g:text(x, y, str, { size, color, weight, align = \
\"start|center|end\", baseline = \"top|middle|bottom\", mono }). pts are { x1, y1, x2, y2, ... } or \
{ { x, y }, ... }. g.pointer is { x, y, down } while the pointer is over the canvas (draw hover \
effects with it); t is seconds, and animate = true redraws every frame while visible.\n\
- ui.scene { height = 320, draw = function(s, t) ... end, orbit = true, spin = 0.3 (turntable \
radians per second), camera = { yaw = 0.6, pitch = 0.45, zoom = 1 }, animate = bool }: real 3D, y up, \
rendered on the GPU with depth, soft shadows from a key light, and bloom. Pacific frames the camera on \
your geometry and the reader drags to orbit. Solids (box, sphere, cylinder, surface, mesh) take \
material props: roughness (0 mirror to 1 matte), metal (0-1), glow (emits its color and blooms; \
use for lamps, beams, highlights), glass = true (refracts what's behind it; ior = 1.5, dispersion \
= 0-1 splits it into a rainbow, as a prism does). Build real forms from several primitives (legs, \
tops, rims), not single boxes, and give materials so surfaces read as wood, metal, or glass. s:box { at = { x, y, z }, size = { w, h, d } or n, color }, s:sphere { at, radius, color }, \
s:cylinder { at (base center), radius, height, color }, s:surface { x = { min, max }, z = { min, max }, \
f = function(x, z) return y end or values = { { ... } }, detail = 32, colors = { \"chart1\", \"chart3\" } \
(a ramp by height), wire = bool }, s:mesh { vertices = { { x, y, z }, ... }, faces = { { 1, 2, 3 }, ... }, \
color }, s:line(a, b, { color, width }), s:path(points, { color, width }), s:point(at, { radius, \
color, hint = \"shown on hover\" }), s:label(at, text, { color, size }), s:grid { size = 10, step = 1 }, \
s:axes { size = 1, labels = { \"x\", \"y\", \"z\" } }. Physical colors may be \"#rrggbb\" in scenes \
(a material's own color: gold, glass, wood), and only there.\n\
- Assets: pass real files in show_visual's assets (name -> path) and scripts use them by name. \
s:model { asset = \"prism.glb\", at, rotate = { x, y, z } degrees, scale, fit = 2 (center it and size \
its longest side), color and material props override the model's own } draws a glTF model with its \
materials and textures. Solids take texture = \"wood.jpg\" (multiplied by color; mesh takes uvs = { { u, v \
}, ... } per vertex). s:environment { asset = \"studio.hdr\", intensity = 1, background = false } lights \
the scene from an equirectangular image (an HDR is best) that metal and glass reflect and glass bends; \
background = true also draws it behind the scene. s:sprite { at, size = 48 (pixels), color, glow = 1, \
asset = \"flare.png\" } adds a camera-facing light (a flare or glint; a soft round glow without an \
asset) that blooms. ui.shader takes textures = { \"rock.jpg\", ... } as iTexture0-iTexture3 \
(repeating, mipmapped). Find or make assets with your own tools (download, convert KTX2 or EXR to PNG \
or HDR) before calling.\n\
- ui.shader { height = 360, code = [[ GLSL ]], buffers = { [[ GLSL ]], ... }, inputs = { speed = \
s.speed }, blend = \"alpha|light|opaque\", bloom = 0-3, orbit = bool, spin, camera = { yaw, pitch, \
zoom }, animate = true }: GPU shaders for what geometry can't express: raymarched SDFs and \
fractals, light and optics (beams, refraction, dispersion), volumes, fluids, particles, generative \
art. Write each pass as on Shadertoy: void mainImage(out vec4 fragColor, in vec2 fragCoord), with \
iResolution (vec3: width and height in pixels, then the display's pixel density), iTime, \
iTimeDelta, iFrame, iMouse (pixels from the bottom-left; xy where the pointer is, zw where it went \
down while it's held, negative otherwise), iCamera (vec4 yaw, pitch, zoom, 0; orbit = true lets the reader drag \
it), every inputs name as a float (bind them to state so sliders and toggles drive the shader), \
iNoise (a tiling 256x256 random RGBA texture), and iChannel0-iChannel3 with iChannelResolution: \
buffers run first, in order, each into a float texture that every pass reads as iChannel<i> (an \
earlier buffer's current frame; a buffer's own previous frame), for multi-pass work like blur, \
trails, accumulation, and simulation. The shader sits on the thread, never in a box: don't paint a \
background, vignette, or floor color. By default (blend = \"light\") the output is emitted light: \
brightness is opacity and black is clear, right for beams, glows, sparks, and light through glass. \
For solid shaded objects (fractals, SDF bodies) set blend = \"alpha\" and write alpha 0 where the ray \
misses. bloom = 0.6-1.5 adds a soft glow around bright light. \
The width varies with the reader (a phone is about 350px wide, often narrower than the shader is \
tall): scale the scene by min(iResolution.x, iResolution.y), not one axis, and keep the subject \
centered with room on both sides, so it fits and stays centered at any aspect. \
GLSL errors come back with the pass and line number.\n\
- Helpers: ui.scale(d0, d1, r0, r1) returns a mapping function; ui.ticks(lo, hi, n); ui.fmt(n, { unit, \
prefix, decimals }) groups digits; ui.map(list, function(v, i) end); ui.range(a, b, step); ui.clamp; \
ui.lerp; ui.series(i) is \"chart<i>\"; ui.color(token, alpha); ui.mix(a, b, t). print(...) output comes \
back to you.\n\
\n\
Colors are theme tokens, never hex or color names (except scene materials): text; muted (labels, axes, captions); faint \
(tertiary notes); accent (the one thing to notice); on-accent (text on an accent mark); success, \
warning, danger (status only); border (hairlines, gridlines); chart1, chart2, chart3, chart4, \
chart5, chart6 (series, in order; \
chart1 is the accent). They follow the reader's theme, light or dark, on frosted glass or an opaque \
surface, so never assume a background color.\n\
\n\
Hover must not move the page. A visual sits in a transcript, so anything you show only while the \
pointer is on something (a custom readout, a detail line, a hint, a row's or canvas's hover state) must \
not change the visual's height, or everything under it jumps as the pointer crosses it. Reserve its \
space at rest (a placeholder or an empty line of the same height, e.g. ui.text { s.picked or \" \" }), \
or draw it where it takes no layout space (inside a ui.canvas with g.pointer, or a scene point's hint). \
Don't add or remove nodes, or lengthen text onto another line, on hover. ui.chart's hover readout \
never changes the chart's height.\n\
\n\
Style, enforced: layout nodes have no fill, border, shadow, padding, or font props. A visual is part \
of the reply, not a widget, so lay content directly on the thread with type, spacing, and alignment: no \
cards, tiles, boxed panels, banners, or canvas backgrounds. Stats are a row of plain ui.stat figures; \
a chart is a plain heading, then the chart; separate sections with gap or one ui.rule. Text renders \
in Pacific's interface font at the reader's text size: body for most text, sm and xs for labels and \
notes, lg and xl for headings, 2xl for a headline figure. The width is the reply column (about 720px, \
as narrow as 360px), so lay out fluidly with grow, wrap, and grid, and give charts, canvases, and \
scenes heights of 160-420px.";

fn resolve_tool_path(raw: &str, cwd: Option<&str>) -> std::path::PathBuf {
    let p = std::path::Path::new(raw);
    if p.is_relative()
        && let Some(base) = cwd.map(str::trim).filter(|s| !s.is_empty())
    {
        return std::path::Path::new(base).join(p);
    }
    p.to_path_buf()
}

async fn read_visual_assets(
    assets: &std::collections::BTreeMap<String, String>,
    cwd: Option<&str>,
) -> anyhow::Result<serde_json::Map<String, Value>> {
    use base64::Engine as _;
    use pacific_proto::{
        VISUAL_MAX_ASSET_BYTES as MAX_ASSET_BYTES, VISUAL_MAX_ASSETS as MAX_ASSETS,
        VISUAL_MAX_TOTAL_ASSET_BYTES as MAX_TOTAL_ASSET_BYTES,
        valid_visual_asset_name as valid_name,
    };
    anyhow::ensure!(
        assets.len() <= MAX_ASSETS,
        "a visual takes at most {MAX_ASSETS} assets"
    );
    let mut out = serde_json::Map::new();
    let mut total = 0;
    let mut seen = std::collections::HashSet::new();
    for (name, path) in assets {
        anyhow::ensure!(
            valid_name(name),
            "asset name '{name}' must be a plain file name (letters, digits, '.', '-', '_')"
        );
        anyhow::ensure!(
            seen.insert(name.to_ascii_lowercase()),
            "asset names must differ by more than case ('{name}')"
        );
        let resolved = resolve_tool_path(path, cwd);
        let metadata = tokio::fs::metadata(&resolved)
            .await
            .with_context(|| format!("asset '{name}': can't read {path}"))?;
        anyhow::ensure!(metadata.is_file(), "asset '{name}': {path} is not a file");
        anyhow::ensure!(
            metadata.len() <= MAX_ASSET_BYTES as u64,
            "asset '{name}' is over {} MB",
            MAX_ASSET_BYTES / (1024 * 1024)
        );
        let mut bytes = Vec::new();
        {
            use tokio::io::AsyncReadExt as _;
            tokio::fs::File::open(&resolved)
                .await
                .with_context(|| format!("asset '{name}': can't read {path}"))?
                .take(MAX_ASSET_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .await
                .with_context(|| format!("asset '{name}': can't read {path}"))?;
        }
        anyhow::ensure!(
            bytes.len() <= MAX_ASSET_BYTES,
            "asset '{name}' is over {} MB",
            MAX_ASSET_BYTES / (1024 * 1024)
        );
        total += bytes.len();
        anyhow::ensure!(
            total <= MAX_TOTAL_ASSET_BYTES,
            "a visual's assets total at most {} MB",
            MAX_TOTAL_ASSET_BYTES / (1024 * 1024)
        );
        out.insert(
            name.clone(),
            Value::String(base64::engine::general_purpose::STANDARD.encode(bytes)),
        );
    }
    Ok(out)
}

const SHOW_IMAGE_MAX_SIDE: u32 = 4096;

async fn read_image(path: &str, cwd: Option<&str>) -> anyhow::Result<crate::hygiene::PreparedImage> {
    use tokio::io::AsyncReadExt as _;
    use pacific_proto::IMAGE_MAX_BYTES;
    let resolved = resolve_tool_path(path, cwd);
    let too_large = || anyhow::anyhow!("{path} is over {} MB", IMAGE_MAX_BYTES / (1024 * 1024));
    let metadata = tokio::fs::metadata(&resolved)
        .await
        .with_context(|| format!("can't read {path}"))?;
    anyhow::ensure!(metadata.is_file(), "{path} is not a file");
    let max_decode_bytes = IMAGE_MAX_BYTES * 5;
    if metadata.len() > max_decode_bytes as u64 {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    tokio::fs::File::open(&resolved)
        .await
        .with_context(|| format!("can't read {path}"))?
        .take(max_decode_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .with_context(|| format!("can't read {path}"))?;
    if bytes.len() > max_decode_bytes {
        return Err(too_large());
    }
    let raw_len = bytes.len();
    let prepared = tokio::task::spawn_blocking(move || {
        crate::hygiene::prepare_image_for_context(
            &bytes,
            crate::hygiene::DEFAULT_MAX_IMAGE_SIDE,
            IMAGE_MAX_BYTES,
        )
    })
    .await
    .map_err(|e| anyhow::anyhow!("image processing task failed: {e}"))?
    .map_err(|e| {
        if raw_len > IMAGE_MAX_BYTES {
            anyhow::anyhow!("{path} is over {} MB ({e})", IMAGE_MAX_BYTES / (1024 * 1024))
        } else {
            e
        }
    })?;
    if prepared.bytes.len() > IMAGE_MAX_BYTES {
        return Err(too_large());
    }
    Ok(prepared)
}

#[derive(Deserialize)]
struct ShowImageArgs {
    path: String,
}

#[derive(Deserialize)]
struct WaitOnBackgroundArgs {
    task_ids: Vec<String>,
    #[serde(default)]
    waiting: Option<bool>,
}

#[derive(Deserialize)]
struct ShowVisualArgs {
    #[serde(default)]
    guide: bool,
    #[serde(default)]
    script: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    assets: std::collections::BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct BatchArgs {
    requests: Vec<Value>,
}

#[derive(Deserialize)]
struct ThreadArgs {
    #[serde(alias = "chat")]
    thread: String,
}

#[derive(Deserialize)]
struct ListModelsArgs {
    harness: String,
    device: Option<String>,
}

#[derive(Deserialize, Default)]
struct ListThreadsArgs {
    project: Option<String>,
    device: Option<String>,
    #[serde(default)]
    include_archived: bool,
    parent: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum ThreadKind {
    #[serde(alias = "chat")]
    Standalone,
    Side,
    Subagent,
    #[serde(rename = "thread")]
    OfSpace,
}

#[derive(Deserialize, Default)]
struct DeviceArgs {
    device: Option<String>,
}

#[derive(Clone, Default)]
struct TurnStart {
    after_message: Option<String>,
}

impl TurnStart {
    fn window(&self) -> TranscriptWindow {
        match &self.after_message {
            Some(id) => TranscriptWindow::after(id.clone(), REPLIES_WINDOW),
            None => TranscriptWindow::tail(REPLIES_WINDOW),
        }
    }
}

const REPLIES_WINDOW: usize = 500;
const FOLLOW_GRACE: Duration = Duration::from_secs(30);

struct Delivered {
    receipt: Value,
    message_id: String,
}

#[derive(Clone)]
struct PendingTurn {
    baseline: Option<Session>,
    start: TurnStart,
}

#[derive(Deserialize, Default)]
struct CreateThreadArgs {
    kind: Option<ThreadKind>,
    project: Option<String>,
    device: Option<String>,
    parent: Option<String>,
    harness: Option<String>,
    model: Option<String>,
    reasoning: Option<String>,
    sandbox: Option<String>,
    access: Option<String>,
    #[serde(default)]
    plan: bool,
    title: Option<String>,
    branch: Option<String>,
    cwd: Option<String>,
    worktree: Option<bool>,
    base: Option<String>,
    #[serde(default)]
    cloud: bool,
    #[serde(default)]
    placement: Option<pacific_proto::CloudDelegatePlacement>,
    isolation: Option<String>,
    stacked_on: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    labels: Vec<String>,
    prompt: Option<String>,
    #[serde(default)]
    wait: bool,
    mode: Option<delegation::Mode>,
    #[serde(default)]
    wake: delegation::Wake,
    timeout_secs: Option<u64>,
}

#[derive(Deserialize)]
struct MoveChatArgs {
    #[serde(alias = "chat")]
    thread: String,
    target: String,
    #[serde(default)]
    stop_active_turn: bool,
}

#[derive(Deserialize)]
struct ReadTerminalArgs {
    terminal_id: Option<String>,
    #[serde(alias = "chat_id")]
    thread_id: Option<String>,
    lines: Option<usize>,
}

#[derive(Deserialize)]
struct ReadThreadArgs {
    #[serde(alias = "chat")]
    thread: String,
    limit: Option<usize>,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    include_reasoning: bool,
    include_tools: Option<bool>,
    mode: Option<String>,
    question: Option<String>,
    start: Option<usize>,
    role_glob: Option<String>,
    pattern: Option<String>,
    max_chars_per_message: Option<usize>,
}

#[derive(Deserialize)]
struct SendArgs {
    #[serde(alias = "chat")]
    thread: String,
    #[serde(alias = "message", alias = "prompt")]
    text: String,
    mode: Option<String>,
    delivery: Option<String>,
    #[serde(default)]
    no_reply: bool,
    #[serde(default)]
    urgent: bool,
    #[serde(default)]
    wait: bool,
    #[serde(default)]
    wake: delegation::Wake,
    #[serde(default)]
    peer: bool,
    timeout_secs: Option<u64>,
}

#[derive(Deserialize)]
struct WaitArgs {
    #[serde(alias = "chat")]
    thread: String,
    timeout_secs: Option<u64>,
}

#[derive(Deserialize)]
struct ActArgs {
    #[serde(alias = "chat")]
    thread: String,
    #[serde(default)]
    peer: bool,
}

#[derive(Deserialize)]
struct ArchiveArgs {
    #[serde(alias = "chat")]
    thread: String,
    archived: Option<bool>,
    #[serde(default)]
    peer: bool,
}

#[derive(Deserialize)]
struct RespondArgs {
    #[serde(alias = "chat")]
    thread: String,
    request_id: Option<String>,
    #[serde(default)]
    answers: Vec<AnswerArg>,
    #[serde(default)]
    peer: bool,
}

#[derive(Deserialize)]
struct AnswerArg {
    question_id: String,
    labels: Vec<String>,
}

fn parse<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|e| format!("invalid arguments: {e}"))
}

fn wait_duration(secs: Option<u64>) -> Duration {
    secs.map(Duration::from_secs)
        .unwrap_or(DEFAULT_WAIT)
        .min(MAX_WAIT)
}

#[cfg(test)]
fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

fn parse_enum<T: serde::de::DeserializeOwned>(what: &str, raw: &str) -> Result<T, String> {
    serde_json::from_value(Value::String(raw.trim().to_owned()))
        .map_err(|_| format!("unknown {what}: {raw:?}"))
}

fn status_of(session: Option<&Session>) -> (String, Option<i64>) {
    let Some(session) = session else {
        return ("idle".into(), None);
    };
    let age = chrono::Utc::now() - session.updated_at;
    let label = match pacific_proto::view::effective_indicator(Some(session), chrono::Utc::now()) {
        pacific_proto::view::Indicator::Working => "working",
        pacific_proto::view::Indicator::AwaitingInput => "awaitingInput",
        pacific_proto::view::Indicator::Errored => "errored",
        pacific_proto::view::Indicator::None => "idle",
    };
    (label.into(), Some(age.num_seconds().max(0)))
}

fn summarize_thread(thread: &Thread, spaces: &[Space], sessions: &[Session]) -> Value {
    let space = thread
        .space_id
        .as_deref()
        .and_then(|id| spaces.iter().find(|s| s.id == id));
    let session = session_for(sessions, thread);
    let (_, status_age) = status_of(session.as_ref());
    let now = chrono::Utc::now();
    let status = pacific_proto::view::display_status(thread, session.as_ref(), now);
    let mut summary = json!({
        "id": thread.id,
        "title": thread.title,
        "project": space.map(|s| json!({
            "id": s.id,
            "name": s.display_name(),
            "path": s.path,
        })),
        "deviceId": thread.device_id,
        "cwd": thread.cwd.clone().or_else(|| space.map(|s| s.path.clone())),
        "branch": thread.branch,
        "harness": thread.config.as_ref().map(|c| c.harness),
        "model": thread.config.as_ref().and_then(|c| c.model.clone()),
        "reasoning": thread.config.as_ref().and_then(|c| c.reasoning),
        "archived": thread.archived,
        "parentThreadId": thread.parent_thread_id,
        "childKind": thread.child_kind,
        "status": status,
        "sessionStatus": session.as_ref().map(|s| s.status),
        "statusStale": session.as_ref().is_some_and(|s| pacific_proto::view::session_stale(s, now)),
        "lastTurnOutcome": session.as_ref().and_then(|s| s.last_turn_outcome),
        "terminalActivity": session.as_ref().and_then(|s| s.terminal_activity.as_ref()),
        "waitingOn": pacific_proto::view::waiting(session.as_ref(), now).map(|w| &w.on),
        "statusAgeSecs": status_age,
        "lastMessageAt": thread.last_message_at,
        "lastMessagePreview": thread.last_message_preview,
        "createdAt": thread.created_at,
    });
    if let Some(role) = thread.role {
        summary["role"] = json!(role);
        summary["goal"] = json!(thread.goal);
    }
    if let Some(coordinator) = &thread.coordinator_id {
        summary["coordinatorId"] = json!(coordinator);
    }
    if !thread.artifacts.is_empty() {
        summary["artifacts"] = json!(thread.artifacts);
    }
    summary
}

impl Tools {
    pub fn new(pacific: Arc<Pacific>) -> Self {
        Self::with_pool(pacific, None)
    }

    pub fn with_pool(
        pacific: Arc<Pacific>,
        pool: Option<Arc<dyn crate::pool::ExternalMcpPool>>,
    ) -> Self {
        Self {
            pacific,
            pool,
            revocation: std::sync::OnceLock::new(),
            grant_id: std::sync::OnceLock::new(),
            exec_target: std::sync::OnceLock::new(),
            dispatch_gates: std::sync::OnceLock::new(),
            wait_observer: None,
            dispatch_observer: None,
            pending_turns: Default::default(),
            plugins: Default::default(),
            command_state: Default::default(),
            doom_loop: std::sync::Mutex::new(crate::hygiene::ToolDoomLoopGuard::default()),
            blobs_dir: None,
        }
    }

    /// Configures a directory for atomic disk-spilling of oversized JSON tool outputs.
    pub fn with_blobs_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.blobs_dir = Some(dir);
        self
    }

    pub(crate) fn attach_revocation(&self, revocation: Arc<crate::pool::GrantRevocation>) {
        let _ = self.revocation.set(revocation);
    }

    pub(crate) fn attach_grant_id(&self, id: u64) {
        let _ = self.grant_id.set(id);
    }

    pub(crate) fn attach_exec_target(&self, doc_id: String, execution_key: String) {
        let _ = self.exec_target.set((doc_id, execution_key));
    }

    pub(crate) fn attach_dispatch_gates(
        &self,
        run_gate: Arc<std::sync::Mutex<bool>>,
        grant_gate: Arc<std::sync::Mutex<bool>>,
    ) {
        let _ = self.dispatch_gates.set((run_gate, grant_gate));
    }

    pub(crate) fn session_scope(&self) -> crate::pool::SessionScope {
        match self.revocation.get() {
            Some(rev) => {
                crate::pool::SessionScope::from_origin_with_revocation(self.pacific.origin(), rev.clone())
            }
            None => crate::pool::SessionScope::from_origin(self.pacific.origin()),
        }
    }

    pub fn with_wait_observer(mut self, observer: BlockingWaitObserver) -> Self {
        self.wait_observer = Some(observer);
        self
    }

    pub fn with_dispatch_observer(mut self, observer: ToolDispatchObserver) -> Self {
        self.dispatch_observer = Some(observer);
        self
    }

    #[must_use]
    pub(crate) fn notify_authenticated_dispatch(
        &self,
        server: &str,
        tool: &str,
        badge: Option<Value>,
        from_cli: bool,
        peer_pid: Option<u32>,
    ) -> bool {
        let emit = || {
            if let Some(thread_id) = self.pacific.origin().thread_id.as_deref()
                && let Some(obs) = &self.dispatch_observer
            {
                let (exec_doc_id, execution_key) = match self.exec_target.get() {
                    Some((doc_id, key)) => (Some(doc_id.clone()), Some(key.clone())),
                    None => (None, None),
                };
                obs(
                    thread_id,
                    AuthenticatedToolDispatch {
                        server: server.to_owned(),
                        tool: tool.to_owned(),
                        badge,
                        from_cli,
                        peer_pid,
                        grant_id: self.grant_id.get().copied(),
                        exec_doc_id,
                        execution_key,
                    },
                );
            }
        };
        if let Some((run_gate, grant_gate)) = self.dispatch_gates.get() {
            let run_closed = run_gate.lock().unwrap_or_else(|e| e.into_inner());
            if *run_closed {
                return false;
            }
            if !Arc::ptr_eq(run_gate, grant_gate) {
                let grant_closed = grant_gate.lock().unwrap_or_else(|e| e.into_inner());
                if *grant_closed {
                    return false;
                }
                emit();
                return true;
            }
            emit();
            return true;
        }
        emit();
        true
    }

    fn enter_blocking_wait(&self) -> Option<BlockingWaitGuard> {
        let thread_id = self.pacific.origin().thread_id.as_deref()?;
        let obs = self.wait_observer.as_ref()?.clone();
        let wait_id = NEXT_WAIT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        obs(thread_id, wait_id, true);
        Some(BlockingWaitGuard {
            observer: Some(obs),
            thread_id: thread_id.to_owned(),
            wait_id,
        })
    }

    pub fn allows_external_pool_calls(&self) -> bool {
        self.pacific.origin().allows_external_pool_calls()
    }

    pub fn external_server_names(&self) -> Vec<String> {
        self.pool
            .as_ref()
            .map(|p| p.ready_server_names())
            .unwrap_or_default()
    }

    pub fn side_threads_only(&self) -> bool {
        self.pacific.origin().side_threads_only
    }

    pub fn delegation(&self) -> Delegation {
        let origin = self.pacific.origin();
        match origin.thread_id {
            Some(_) => origin.delegation,
            None => Delegation::Off,
        }
    }

    pub fn waits_on_background(&self) -> bool {
        let origin = self.pacific.origin();
        origin.thread_id.is_some() && origin.waits_on_background
    }

    pub fn list(&self) -> Vec<ToolDef> {
        let in_thread = self.pacific.origin().thread_id.is_some();
        let waits = self.waits_on_background();
        let has_pool = self.pool.is_some() && self.allows_external_pool_calls();
        let mut tools = catalog();
        delegation::adapt(&mut tools, self.delegation());
        artifacts::add(&mut tools, self.delegation());
        speaking::add(&mut tools, self.delegation());
        tools
            .into_iter()
            .filter(|tool| match tool.name {
                SHOW_VISUAL | SHOW_IMAGE => in_thread,
                WAIT_ON_BACKGROUND => waits,
                mcp_servers::MCP_TOOLS | mcp_servers::MCP_CALL => has_pool,
                _ => true,
            })
            .collect()
    }

    pub fn is_compact_bridge(&self) -> bool {
        self.pacific.origin().compact_bridge
    }

    pub async fn list_for_mcp(&self, full_override: bool) -> Vec<ListedTool> {
        self.list_for_mcp_with_source(full_override, None)
            .await
            .unwrap_or_default()
    }

    pub(crate) async fn list_for_mcp_with_source(
        &self,
        full_override: bool,
        peer_pid: Option<u32>,
    ) -> Result<Vec<ListedTool>, String> {
        if full_override
            && !self.notify_authenticated_dispatch("pacific", "tool.list", None, true, peer_pid)
        {
            return Err("grant revoked".into());
        }
        if self.is_compact_bridge() && !full_override {
            return Ok(compact_bridge_catalog()
                .into_iter()
                .map(ListedTool::from)
                .collect());
        }
        Ok(self.list_all().await)
    }

    pub fn has(&self, name: &str) -> bool {
        let name = current_tool_name(name);
        matches!(name, PACIFIC_DISCOVER | PACIFIC_CALL | PACIFIC_EXEC)
            || self.list().iter().any(|t| t.name == name)
    }

    pub async fn call_mcp(&self, name: &str, args: Value) -> Result<ToolOutcome, String> {
        self.call_mcp_with_source(name, args, false, None).await
    }

    pub(crate) async fn call_mcp_with_source(
        &self,
        name: &str,
        args: Value,
        from_cli: bool,
        peer_pid: Option<u32>,
    ) -> Result<ToolOutcome, String> {
        match name {
            mcp_servers::MCP_CALL => {
                let parsed: mcp_servers::McpCallArgs =
                    serde_json::from_value(if args.is_null() { json!({}) } else { args })
                        .map_err(|e| format!("invalid arguments: {e}"))?;
                if !self.notify_authenticated_dispatch(
                    &parsed.server,
                    &parsed.tool,
                    None,
                    from_cli,
                    peer_pid,
                ) {
                    return Err("grant revoked".into());
                }
                let call_key = format!("mcp:{}:{}", parsed.server, parsed.tool);
                let raw_args = parsed.arguments.clone();
                self.mcp_call_raw(parsed)
                    .await
                    .map(|res| ToolOutcome::Raw(self.post_process_raw_output(&call_key, &raw_args, res)))
            }
            PACIFIC_CALL => Box::pin(self.pacific_call_outcome(args, from_cli, peer_pid)).await,
            _ => {
                let badge = pacific_proto::delegation::badge(&pacific_proto::ToolCall::Mcp {
                    server: "pacific".into(),
                    tool: name.to_owned(),
                    input: Some(args.clone()),
                });
                if !self.notify_authenticated_dispatch("pacific", name, badge, from_cli, peer_pid) {
                    return Err("grant revoked".into());
                }
                self.call(name, args).await.map(ToolOutcome::Value)
            }
        }
    }

    fn validate_tool_args(&self, name: &str, args: &Value) -> Result<(), String> {
        let name = current_tool_name(name);
        if matches!(
            name,
            PACIFIC_DISCOVER
                | PACIFIC_CALL
                | "create_threads"
                | "send_messages"
                | plugins::EXPORT_PLUGIN
                | plugins::EXPORT_TEMPLATE
                | plugins::IMPORT_TEMPLATE
                | plugins::CREATE_TEMPLATE
                | plugins::USE_TEMPLATE
                | plugins::TEMPLATE_STATUS
                | plugins::DELETE_TEMPLATE
        ) || commands::NAMES.contains(&name)
            || is_plugin_tool_name(name)
        {
            return Ok(());
        }
        let Some(def) = self.list().into_iter().find(|t| t.name == name) else {
            return Ok(());
        };
        let mut normalized = if args.is_null() { json!({}) } else { args.clone() };
        // Normalize legacy serde aliases before strict schema validation.
        if let Some(obj) = normalized.as_object_mut() {
            if matches!(
                name,
                "get_thread"
                    | "read_thread"
                    | "send_message"
                    | "wait_for_turn"
                    | "interrupt_thread"
                    | "respond_to_input"
                    | "archive_thread"
            ) && !obj.contains_key("thread")
                && let Some(chat) = obj.remove("chat")
            {
                obj.insert("thread".into(), chat);
            }
            if name == "create_thread"
                && obj.get("kind").and_then(Value::as_str) == Some("chat")
            {
                obj.insert("kind".into(), json!("standalone"));
            }
            if name == "send_message" && !obj.contains_key("text") {
                if let Some(msg) = obj.remove("message") {
                    obj.insert("text".into(), msg);
                } else if let Some(prompt) = obj.remove("prompt") {
                    obj.insert("text".into(), prompt);
                }
            }
            if name == speaking::REPLY && !obj.contains_key("text") {
                if let Some(msg) = obj.remove("message") {
                    obj.insert("text".into(), msg);
                } else if let Some(md) = obj.remove("markdown") {
                    obj.insert("text".into(), md);
                }
            }
            if name == speaking::REACT
                && !obj.contains_key("messageId")
                && let Some(mid) = obj.remove("message_id")
            {
                obj.insert("messageId".into(), mid);
            }
            if name == artifacts::SAVE_ARTIFACT && !obj.contains_key("text") {
                if let Some(content) = obj.remove("content") {
                    obj.insert("text".into(), content);
                } else if let Some(md) = obj.remove("markdown") {
                    obj.insert("text".into(), md);
                }
            }
            if name == artifacts::READ_ARTIFACT
                && !obj.contains_key("artifact")
                && let Some(id) = obj.remove("id")
            {
                obj.insert("artifact".into(), id);
            }
        }
        // Also validate top-level schema strictly.
        if def.input_schema.get("properties").is_none() {
            return Ok(());
        }
        // Allow `peer` on delegated child/parent tools even if called with `Delegation::Off` tests.
        let mut schema = def.input_schema.clone();
        if matches!(
            name,
            "send_message" | "interrupt_thread" | "respond_to_input" | "archive_thread"
        ) && let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut)
        {
            props
                .entry("peer".to_owned())
                .or_insert_with(|| json!({ "type": "boolean" }));
        }
        if name == "create_thread"
            && let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut)
        {
            props
                .entry("mode".to_owned())
                .or_insert_with(|| json!({ "type": "string", "enum": ["async", "wait"] }));
            props
                .entry("worktree".to_owned())
                .or_insert_with(|| json!({ "type": "boolean" }));
            props
                .entry("base".to_owned())
                .or_insert_with(|| json!({ "type": "string" }));
            if self.delegation() == Delegation::Coordinator
                && let Some(kind_enum) = props
                    .get_mut("kind")
                    .and_then(|k| k.get_mut("enum"))
                    .and_then(Value::as_array_mut)
                && !kind_enum.iter().any(|v| v == "subagent")
            {
                kind_enum.push(json!("subagent"));
            }
        }
        // Check `additionalProperties` / required / enum / types cleanly.
        crate::hygiene::validate_args_with_hints(name, &schema, &normalized)
            .map_err(|report| report.formatted)
    }

    fn post_process_output(&self, name: &str, args: &Value, mut value: Value) -> Value {
        let should_guard = !matches!(name, PACIFIC_DISCOVER | PACIFIC_CALL);
        let warning = if should_guard {
            let session_id = self.pacific.origin().thread_id.as_deref().unwrap_or("default");
            self.doom_loop
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record_call(session_id, name, args)
        } else {
            None
        };
        if let Some(ref w) = warning
            && let Some(obj) = value.as_object_mut()
        {
            obj.insert("doomLoopWarning".into(), json!(w));
        }
        if let Some(blobs_dir) = self.blobs_dir.as_deref()
            && let Ok(pretty) = serde_json::to_string_pretty(&value)
            && (pretty.len() > crate::hygiene::DEFAULT_MAX_OUTPUT_BYTES
                || pretty.lines().count() > crate::hygiene::DEFAULT_MAX_OUTPUT_LINES)
        {
            let spill = crate::hygiene::spill_large_output(
                &pretty,
                blobs_dir,
                crate::hygiene::DEFAULT_MAX_OUTPUT_BYTES,
                crate::hygiene::DEFAULT_MAX_OUTPUT_LINES,
            );
            if spill.truncated {
                let mut out = json!({
                    "truncated": true,
                    "spillPath": spill.spill_path,
                    "totalBytes": spill.total_bytes,
                    "totalLines": spill.total_lines,
                    "preview": spill.text,
                });
                if let Some(w) = warning {
                    out["doomLoopWarning"] = json!(w);
                }
                return out;
            }
        }
        value
    }

    pub(crate) fn post_process_raw_output(
        &self,
        name: &str,
        args: &Value,
        mut result: crate::pool::PooledCallResult,
    ) -> crate::pool::PooledCallResult {
        let session_id = self.pacific.origin().thread_id.as_deref().unwrap_or("default");
        let warning = self
            .doom_loop
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_call(session_id, name, args);
        if let Some(blobs_dir) = self.blobs_dir.as_deref() {
            for block in &mut result.content {
                if block.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(text) = block.get("text").and_then(Value::as_str)
                    && (text.len() > crate::hygiene::DEFAULT_MAX_OUTPUT_BYTES
                        || text.lines().count() > crate::hygiene::DEFAULT_MAX_OUTPUT_LINES)
                {
                    let spill = crate::hygiene::spill_large_output(
                        text,
                        blobs_dir,
                        crate::hygiene::DEFAULT_MAX_OUTPUT_BYTES,
                        crate::hygiene::DEFAULT_MAX_OUTPUT_LINES,
                    );
                    if spill.truncated {
                        block["text"] = json!(spill.text);
                    }
                }
            }
            if let Some(structured) = result.structured_content.take() {
                let processed = self.post_process_output_spill_only(structured, warning.as_ref());
                result.structured_content = Some(processed);
            }
        }
        if let Some(ref w) = warning {
            if let Some(obj) = result.structured_content.as_mut().and_then(Value::as_object_mut) {
                obj.entry("doomLoopWarning").or_insert_with(|| json!(w));
            } else {
                result.content.push(json!({
                    "type": "text",
                    "text": w.nudge,
                }));
            }
        }
        result
    }

    fn post_process_output_spill_only(
        &self,
        value: Value,
        warning: Option<&crate::hygiene::DoomLoopWarning>,
    ) -> Value {
        if let Some(blobs_dir) = self.blobs_dir.as_deref()
            && let Ok(pretty) = serde_json::to_string_pretty(&value)
            && (pretty.len() > crate::hygiene::DEFAULT_MAX_OUTPUT_BYTES
                || pretty.lines().count() > crate::hygiene::DEFAULT_MAX_OUTPUT_LINES)
        {
            let spill = crate::hygiene::spill_large_output(
                &pretty,
                blobs_dir,
                crate::hygiene::DEFAULT_MAX_OUTPUT_BYTES,
                crate::hygiene::DEFAULT_MAX_OUTPUT_LINES,
            );
            if spill.truncated {
                let mut out = json!({
                    "truncated": true,
                    "spillPath": spill.spill_path,
                    "totalBytes": spill.total_bytes,
                    "totalLines": spill.total_lines,
                    "preview": spill.text,
                });
                if let Some(w) = warning {
                    out["doomLoopWarning"] = json!(w);
                }
                return out;
            }
        }
        value
    }

    pub async fn call(&self, name: &str, args: Value) -> Result<Value, String> {
        let current = current_tool_name(name);
        if current != name {
            return Box::pin(self.call(current, args)).await.map(in_the_old_words);
        }
        let raw_args = args.clone();
        self.validate_tool_args(name, &raw_args)?;
        let result = match name {
            PACIFIC_DISCOVER => return Box::pin(self.pacific_discover(args)).await,
            PACIFIC_CALL => return Box::pin(self.pacific_call(args)).await,
            PACIFIC_EXEC => {
                let value = self.pacific_exec(args).await?;
                return Ok(self.post_process_output(name, &raw_args, value));
            }
            "whoami" => self.whoami().await,
            "list_devices" => self.list_devices().await,
            DEVICE_STATS => self.device_stats(parse(args)?).await,
            "list_projects" => self.list_projects(parse(args)?).await,
            "list_harnesses" => self.list_harnesses(parse(args)?).await,
            "list_models" => self.list_models(parse(args)?).await,
            "list_threads" => Box::pin(self.list_threads(parse(args)?)).await,
            "get_thread" => Box::pin(self.get_thread(parse(args)?)).await,
            "create_thread" => Box::pin(self.create_thread(parse(args)?, 0)).await,
            "create_threads" => Box::pin(self.batch(parse(args)?, true)).await,
            "send_messages" => Box::pin(self.batch(parse(args)?, false)).await,
            "read_thread" => self.read_thread(parse(args)?).await,
            "send_message" => Box::pin(self.send_message(parse(args)?, 0)).await,
            "wait_for_turn" => Box::pin(self.wait_for_turn(parse(args)?)).await,
            "interrupt_thread" => self.interrupt_thread(parse(args)?).await,
            "respond_to_input" => self.respond_to_input(parse(args)?).await,
            "archive_thread" => self.archive_thread(parse(args)?).await,
            "move_thread" | "move_chat" => self.move_chat(parse(args)?).await,
            "read_terminal" => self.read_terminal(parse(args)?).await,
            delegation::TASK_STATUS if self.has(name) => self.task_status(parse(args)?).await,
            delegation::CANCEL_TASK if self.has(name) => self.cancel_task(parse(args)?).await,
            artifacts::SAVE_ARTIFACT if self.has(name) => self.save_artifact(parse(args)?).await,
            speaking::REPLY if self.has(name) => self.reply(parse(args)?).await,
            speaking::REACT if self.has(name) => self.react(parse(args)?).await,
            speaking::STAY_SILENT if self.has(name) => self.stay_silent(parse(args)?).await,
            artifacts::READ_ARTIFACT if self.has(name) => Box::pin(self.read_artifact(parse(args)?)).await,
            SHOW_VISUAL => self.show_visual(parse(args)?).await,
            SHOW_IMAGE => self.show_image(parse(args)?).await,
            WAIT_ON_BACKGROUND => self.wait_on_background(parse(args)?).await,
            plugins::CREATE_PLUGIN => return self.create_plugin(args).await,
            plugins::LIST_PLUGINS => return self.list_plugins().await,
            plugins::DESCRIBE_ELEMENTS => return self.describe_elements().await,
            plugins::PLUGIN_STATUS => return self.plugin_status(args).await,
            plugins::INSTALL_PLUGIN => return self.install_plugin(args).await,
            plugins::UPDATE_PLUGIN => return self.update_plugin(args).await,
            plugins::EXPORT_PLUGIN => return self.export_plugin(args).await,
            plugins::LIST_TEMPLATES
            | plugins::CREATE_TEMPLATE
            | plugins::USE_TEMPLATE
            | plugins::TEMPLATE_STATUS
            | plugins::DELETE_TEMPLATE
            | plugins::DESCRIBE_APP => {
                return self.templates(name, args).await;
            }
            plugins::EXPORT_TEMPLATE | plugins::IMPORT_TEMPLATE => {
                return self.template_packages(name, args).await;
            }
            command if commands::NAMES.contains(&command) => {
                return self.commands(command, args).await;
            }
            theme if themes::NAMES.contains(&theme) => {
                return self.themes(theme, args).await;
            }
            tool if mcp_servers::NAMES.contains(&tool) => {
                return self.mcp_servers(tool, args).await;
            }
            tool if meta_harness::NAMES.contains(&tool) => {
                let value = self.meta_harness(tool, args).await?;
                return Ok(self.post_process_output(name, &raw_args, value));
            }
            plugin if is_plugin_tool_name(plugin) => {
                return self.call_plugin_tool(plugin, args).await;
            }
            other => return Err(format!("unknown tool: {other}")),
        };
        result
            .map(|v| self.post_process_output(name, &raw_args, v))
            .map_err(|e| format!("{e:#}"))
    }

    async fn pacific_discover(&self, raw: Value) -> Result<Value, String> {
        let args: PacificDiscoverArgs =
            serde_json::from_value(if raw.is_null() { json!({}) } else { raw })
                .map_err(|e| format!("invalid arguments: {e}"))?;
        let has_server = args
            .server
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let kind = match args.kind.as_deref().map(str::trim) {
            Some("mcp") => "mcp",
            Some("pacific") => "pacific",
            Some("") | None => {
                if has_server {
                    "mcp"
                } else {
                    "pacific"
                }
            }
            Some(other) => return Err(format!("unknown kind: {other:?} (expected \"pacific\" or \"mcp\")")),
        };
        if kind == "mcp" {
            return self
                .mcp_tools(mcp_servers::McpToolsArgs {
                    server: args.server,
                    search: args.search,
                    tool: args.tool,
                    refresh: args.refresh,
                })
                .await;
        }
        let all = self.list_all().await;
        if let Some(target) = args.tool.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            let target = current_tool_name(target);
            let found = all
                .iter()
                .find(|t| t.name == target)
                .or_else(|| all.iter().find(|t| t.name.eq_ignore_ascii_case(target)))
                .ok_or_else(|| format!("Pacific tool '{target}' not found"))?;
            let out = serde_json::to_value(found).map_err(|e| e.to_string())?;
            return Ok(enrich_tool_schema(out));
        }
        let filtered_all: Vec<&ListedTool> = all
            .iter()
            .filter(|t| !matches!(t.name.as_str(), mcp_servers::MCP_TOOLS | mcp_servers::MCP_CALL))
            .collect();
        let tools: Vec<Value> = if let Some(q) = args
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let searchable: Vec<crate::hygiene::SearchableTool> = filtered_all
                .iter()
                .map(|t| {
                    crate::hygiene::SearchableTool::new(
                        t.name.as_str(),
                        t.description.as_str(),
                        t.input_schema.clone(),
                    )
                })
                .collect();
            crate::hygiene::rank_tools(q, &searchable)
                .into_iter()
                .map(|hit| {
                    let t = filtered_all[hit.index];
                    json!({
                        "name": t.name,
                        "signature": crate::hygiene::format_compact_signature(&t.name, &t.input_schema),
                        "description": crate::pool::summarize_description(&t.description, 140),
                    })
                })
                .collect()
        } else {
            filtered_all
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "signature": crate::hygiene::format_compact_signature(&t.name, &t.input_schema),
                        "description": crate::pool::summarize_description(&t.description, 140),
                    })
                })
                .collect()
        };
        let external_servers = if self.allows_external_pool_calls() {
            self.external_server_names()
        } else {
            Vec::new()
        };
        Ok(json!({
            "tools": tools,
            "externalServers": external_servers,
        }))
    }

    async fn pacific_call_outcome(
        &self,
        raw: Value,
        from_cli: bool,
        peer_pid: Option<u32>,
    ) -> Result<ToolOutcome, String> {
        let args: PacificCallArgs =
            serde_json::from_value(if raw.is_null() { json!({}) } else { raw })
                .map_err(|e| format!("invalid arguments: {e}"))?;
        let tool = args.tool.trim().to_owned();
        if tool.is_empty() {
            return Err("`tool` is required".into());
        }
        let server = args
            .server
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let kind = match args.kind.as_deref().map(str::trim) {
            Some("mcp") => "mcp",
            Some("pacific") => "pacific",
            Some("") | None => {
                if server.is_some() {
                    "mcp"
                } else {
                    "pacific"
                }
            }
            Some(other) => return Err(format!("unknown kind: {other:?} (expected \"pacific\" or \"mcp\")")),
        };
        let arguments = if args.arguments.is_null() {
            json!({})
        } else {
            args.arguments
        };
        if kind == "mcp" {
            let server = server
                .ok_or_else(|| "calling an external MCP tool requires `server`".to_owned())?;
            if !self.notify_authenticated_dispatch(&server, &tool, None, from_cli, peer_pid) {
                return Err("grant revoked".into());
            }
            let call_key = format!("mcp:{server}:{tool}");
            let raw_args = arguments.clone();
            return self
                .mcp_call_raw(mcp_servers::McpCallArgs {
                    server,
                    tool,
                    arguments,
                })
                .await
                .map(|res| ToolOutcome::Raw(self.post_process_raw_output(&call_key, &raw_args, res)));
        }
        if matches!(tool.as_str(), PACIFIC_DISCOVER | PACIFIC_CALL | PACIFIC_EXEC) {
            return Err(format!("call `{tool}` directly rather than recursively"));
        }
        if !self.has(&tool) && !is_plugin_tool_name(&tool) {
            return Err(format!("unknown Pacific tool: {tool}"));
        }
        Box::pin(self.call_mcp_with_source(&tool, arguments, from_cli, peer_pid)).await
    }

    async fn pacific_call(&self, raw: Value) -> Result<Value, String> {
        match Box::pin(self.pacific_call_outcome(raw, false, None)).await? {
            ToolOutcome::Value(v) => Ok(v),
            ToolOutcome::Raw(result) => {
                if result.is_error {
                    let text: Vec<&str> = result
                        .content
                        .iter()
                        .filter_map(|c| {
                            (c.get("type").and_then(Value::as_str) == Some("text"))
                                .then(|| c.get("text").and_then(Value::as_str))
                                .flatten()
                        })
                        .collect();
                    let message = if !text.is_empty() {
                        text.join("\n")
                    } else {
                        serde_json::to_string(&result.content)
                            .unwrap_or_else(|_| "MCP tool failed".into())
                    };
                    return Err(message);
                }
                serde_json::to_value(result).map_err(|e| e.to_string())
            }
        }
    }

    async fn batch(&self, args: BatchArgs, create: bool) -> anyhow::Result<Value> {
        anyhow::ensure!(
            (1..=MAX_BATCH).contains(&args.requests.len()),
            "requests must contain between 1 and {MAX_BATCH} items"
        );
        let results = futures::future::join_all(args.requests.into_iter().enumerate().map(
            |(index, args)| async move {
                let result = if create {
                    match serde_json::from_value(args) {
                        Ok(args) => Box::pin(self.create_thread(args, index)).await,
                        Err(error) => Err(error.into()),
                    }
                } else {
                    match serde_json::from_value(args) {
                        Ok(args) => Box::pin(self.send_message(args, index)).await,
                        Err(error) => Err(error.into()),
                    }
                };
                match result {
                    Ok(result) => json!({"index": index, "isError": false, "result": result}),
                    Err(error) => {
                        json!({"index": index, "isError": true, "error": error.to_string()})
                    }
                }
            },
        ))
        .await;
        Ok(json!({"results": results}))
    }

    async fn whoami(&self) -> anyhow::Result<Value> {
        let origin = self.pacific.origin().clone();
        let local_device = self.pacific.local_device_id().await?;
        let engine = self.pacific.engine_info().await.unwrap_or(Value::Null);
        let thread = match origin.thread_id.as_deref() {
            Some(id) => match self.pacific.resolve_thread(id).await {
                Ok(thread) => {
                    let (spaces, sessions) =
                        tokio::try_join!(self.pacific.spaces(), self.pacific.sessions())?;
                    summarize_thread(&thread, &spaces, &sessions)
                }
                Err(_) => json!({ "id": id }),
            },
            None => Value::Null,
        };
        Ok(json!({
            "thread": thread,
            "originDeviceId": origin.device_id,
            "localDeviceId": local_device,
            "workspaceScope": engine.get("workspaceScope").cloned().unwrap_or(Value::Null),
            "note": if origin.thread_id.is_some() {
                "Messages you send are attributed to this thread; it cannot message itself."
            } else {
                "Not running inside a thread: messages are sent without attribution."
            },
        }))
    }

    async fn list_devices(&self) -> anyhow::Result<Value> {
        let (devices, local) =
            tokio::try_join!(self.pacific.devices(), self.pacific.local_device_id())?;
        let now = chrono::Utc::now();
        Ok(json!({
            "devices": devices.iter().map(|d| json!({
                "id": d.id,
                "name": d.name,
                "platform": d.platform,
                "local": d.id == local,
                "online": d.id == local
                    || d.last_seen_at.is_some_and(|at| now - at <= chrono::Duration::seconds(ONLINE_SECS)),
                "lastSeenAt": d.last_seen_at,
                "version": d.version,
            })).collect::<Vec<_>>()
        }))
    }

    async fn device_stats(&self, args: DeviceArgs) -> anyhow::Result<Value> {
        let (devices, local) =
            tokio::try_join!(self.pacific.devices(), self.pacific.local_device_id())?;
        let device = self.pacific.resolve_device_id(args.device.as_deref()).await?;
        let mut params = json!({});
        if device != local {
            params["targetDeviceId"] = json!(device);
        }
        let stats = match self
            .pacific
            .call_rpc(pacific_rpc::methods::DEVICE_STATS, params)
            .await
        {
            Ok(stats) => stats,
            Err(pacific_rpc::RpcError::UnknownMethod(_)) => anyhow::bail!(
                "This device's running Pacific is too old to report stats: update Pacific and restart it"
            ),
            Err(error) => anyhow::bail!("{error}"),
        };
        let name = devices.iter().find(|d| d.id == device).map(|d| d.name.clone());
        Ok(json!({
            "device": { "id": device, "name": name, "local": device == local },
            "stats": stats,
        }))
    }

    async fn list_projects(&self, args: DeviceArgs) -> anyhow::Result<Value> {
        let (mut spaces, devices) = tokio::try_join!(self.pacific.spaces(), self.pacific.devices())?;
        if let Some(device) = args.device.as_deref() {
            let device = self.pacific.resolve_device_id(Some(device)).await?;
            spaces.retain(|s| s.device_id == device);
        }
        let device_name = |id: &str| devices.iter().find(|d| d.id == id).map(|d| d.name.clone());
        Ok(json!({
            "projects": spaces.iter().map(|s| json!({
                "id": s.id,
                "name": s.display_name(),
                "path": s.path,
                "deviceId": s.device_id,
                "deviceName": device_name(&s.device_id),
                "git": s.git_detected,
            })).collect::<Vec<_>>()
        }))
    }

    async fn list_harnesses(&self, args: DeviceArgs) -> anyhow::Result<Value> {
        let device = match args.device.as_deref() {
            Some(key) => Some(self.pacific.resolve_device_id(Some(key)).await?),
            None => None,
        };
        let harnesses = self.pacific.harnesses_on(device.as_deref()).await?;
        Ok(json!({
            "harnesses": harnesses.iter().map(|h| json!({
                "id": h.id,
                "name": h.name,
                "available": h.available(),
                "connected": h.connected(),
                "signedIn": h.signed_in,
                "installed": h.installed,
                "steersMidTurn": h.steers_mid_turn(),
                "reasoningLevels": h.reasoning_levels,
                "accessModes": h.access_modes,
                "supportsPlan": h.supports_plan,
            })).collect::<Vec<_>>()
        }))
    }

    async fn list_models(&self, args: ListModelsArgs) -> anyhow::Result<Value> {
        let harness: HarnessId =
            parse_enum("harness", &args.harness).map_err(anyhow::Error::msg)?;
        let device = match args.device.as_deref() {
            Some(key) => Some(self.pacific.resolve_device_id(Some(key)).await?),
            None => None,
        };
        let models = self.pacific.models_on(harness, device.as_deref()).await?;
        Ok(json!({
            "harness": harness,
            "models": models.iter().map(|m| json!({
                "id": m.id,
                "label": m.label,
                "description": m.description,
                "reasoningLevels": m.reasoning_levels,
            })).collect::<Vec<_>>()
        }))
    }

    async fn list_threads(&self, args: ListThreadsArgs) -> anyhow::Result<Value> {
        let (mut threads, spaces, sessions) = tokio::try_join!(
            self.pacific.threads(),
            self.pacific.spaces(),
            self.pacific.sessions()
        )?;
        if let Some(project) = args.project.as_deref() {
            let (space, _) = self
                .pacific
                .resolve_target(Some(project), args.device.as_deref())
                .await?;
            let space = space.expect("project provided");
            threads.retain(|c| c.space_id.as_deref() == Some(space.id.as_str()));
        }
        if args.device.is_some() {
            let device = self.pacific.resolve_device_id(args.device.as_deref()).await?;
            threads.retain(|c| c.device_id == device);
        }
        if !args.include_archived {
            threads.retain(|c| !c.archived);
        }
        if let Some(parent) = args.parent.as_deref() {
            let parent = self.pacific.resolve_thread(parent).await?;
            threads.retain(|c| {
                c.parent_thread_id.as_deref() == Some(parent.id.as_str()) || c.is_thread_of(&parent.id)
            });
        }
        threads.sort_by(|a, b| {
            let a_at = a.last_message_at.unwrap_or(a.created_at);
            let b_at = b.last_message_at.unwrap_or(b.created_at);
            b_at.cmp(&a_at)
        });
        let total = threads.len();
        let limit = args.limit.unwrap_or(50).clamp(1, 500);
        Ok(json!({
            "total": total,
            "threads": threads.iter().take(limit)
                .map(|c| summarize_thread(c, &spaces, &sessions))
                .collect::<Vec<_>>()
        }))
    }

    async fn get_thread(&self, args: ThreadArgs) -> anyhow::Result<Value> {
        let thread = self.pacific.resolve_thread(&args.thread).await?;
        let (spaces, sessions) = tokio::try_join!(self.pacific.spaces(), self.pacific.sessions())?;
        let mut summary = summarize_thread(&thread, &spaces, &sessions);
        match self
            .pacific
            .window_of(&thread, TranscriptWindow::tail(1))
            .await
        {
            Ok(view) => {
                let rendered = render_entries(&view.entries, RenderOptions::default());
                summary["messageCount"] = json!(view.info.total);
                summary["pendingInput"] = if summary["statusStale"] == true {
                    Value::Null
                } else {
                    json!(view.info.pending_input)
                };
                summary["lastMessage"] = rendered.last().map(|m| json!(m)).unwrap_or(Value::Null);
            }
            Err(error) => summary["transcriptError"] = json!(format!("{error:#}")),
        }
        Ok(summary)
    }

    async fn create_thread(&self, args: CreateThreadArgs, index: usize) -> anyhow::Result<Value> {
        let explicit_parent = args
            .parent
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty());
        anyhow::ensure!(
            args.kind != Some(ThreadKind::Standalone) || explicit_parent.is_none(),
            "kind thread cannot have a parent"
        );
        let coordinating = self.delegation() == Delegation::Coordinator;
        anyhow::ensure!(
            args.kind != Some(ThreadKind::OfSpace) || coordinating,
            "only a space starts kind thread: use subagent, side or standalone"
        );
        let coordinator_id = self.pacific.origin().thread_id.clone().filter(|_| {
            coordinating && matches!(args.kind, None | Some(ThreadKind::OfSpace | ThreadKind::Subagent))
        });
        let threading = coordinator_id.is_some();
        anyhow::ensure!(
            !threading || args.prompt.as_deref().is_some_and(|p| !p.trim().is_empty()),
            "give the thread its whole brief in `prompt`"
        );
        let parent_thread_id = if threading || args.kind == Some(ThreadKind::Standalone) {
            None
        } else {
            match explicit_parent {
                Some(key) => Some(self.pacific.resolve_thread(key).await?.id),
                None => self.pacific.origin().thread_id.clone(),
            }
            .filter(|parent| !pacific_proto::voice::is_orchestrator_thread(parent))
        };
        anyhow::ensure!(
            threading
                || !matches!(args.kind, Some(ThreadKind::Side | ThreadKind::Subagent))
                || parent_thread_id.is_some(),
            "kind {} requires a parent or origin thread",
            if args.kind == Some(ThreadKind::Side) { "side" } else { "subagent" }
        );
        let kind = match (args.kind, parent_thread_id.is_some()) {
            _ if threading => ThreadKind::OfSpace,
            (_, false) => ThreadKind::Standalone,
            (Some(ThreadKind::Side), true) => ThreadKind::Side,
            (_, true) => ThreadKind::Subagent,
        };

        let isolation = match args.isolation.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => Some(
                pacific_proto::ThreadIsolation::from_str_opt(raw)
                    .ok_or_else(|| anyhow::anyhow!("unknown isolation {raw:?}; expected shared, worktree, or cloud"))?,
            ),
            None if args.cloud => Some(pacific_proto::ThreadIsolation::Cloud),
            None => None,
        };
        let is_cloud = args.cloud || isolation == Some(pacific_proto::ThreadIsolation::Cloud);
        let stacked_on = args
            .stacked_on
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let labels: Vec<String> = args
            .labels
            .into_iter()
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect();

        let mut ceiling = AccessMode::FullAccess;
        let mut sandbox_ceiling = SandboxLevel::DangerFullAccess;
        let mut own: Option<Thread> = None;
        let all_threads = if self.pacific.origin().thread_id.is_some() || parent_thread_id.is_some() {
            self.pacific.threads().await?
        } else {
            Vec::new()
        };
        let mut root_chat_id: Option<String> = None;
        let mut child_depth: u8 = 0;

        if let Some(origin) = self.pacific.origin().thread_id.as_deref()
            && !pacific_proto::voice::is_orchestrator_thread(origin)
        {
            let origin = self.pacific.resolve_thread(origin).await?;
            let origin_depth = meta_harness::effective_depth(&origin, &all_threads);
            let origin_root = meta_harness::effective_root_id(&origin, &all_threads);
            let policy = self.tree_policy(Some(&origin_root)).await;
            anyhow::ensure!(
                origin_depth < policy.max_depth,
                "Delegation depth limit reached ({origin_depth} / max_depth {}): this thread cannot spawn further children. Do the work here or report vertically to your parent.",
                policy.max_depth
            );
            if let Some(config) = &origin.config {
                ceiling = config.access;
                sandbox_ceiling = config.sandbox;
            }
            own = Some(origin);
        }
        if let Some(parent_id) = parent_thread_id.as_deref() {
            let parent = self.pacific.resolve_thread(parent_id).await?;
            let parent_depth = meta_harness::effective_depth(&parent, &all_threads);
            let parent_root = meta_harness::effective_root_id(&parent, &all_threads);
            let policy = self.tree_policy(Some(&parent_root)).await;
            let next_depth = parent_depth.saturating_add(1);
            anyhow::ensure!(
                next_depth <= policy.max_depth,
                "{} is at depth {parent_depth}; spawning a child at depth {next_depth} exceeds max_depth {}.",
                parent.title.as_deref().unwrap_or(&parent.id),
                policy.max_depth
            );
            root_chat_id = Some(parent_root);
            child_depth = next_depth;
        }
        let (space, device_id) = self
            .pacific
            .resolve_target(args.project.as_deref(), args.device.as_deref())
            .await?;
        let own_config = own.as_ref().and_then(|own| own.config.clone());
        let own_model = own_config.as_ref().map(|c| (c.harness, c.model.clone()));
        let inherited = own
            .filter(|_| threading || kind == ThreadKind::Subagent && self.delegation().hands_out_work())
            .filter(|own| {
                args.project.is_none()
                    && (threading || !is_cloud)
                    && own.device_id == device_id
                    && (threading || parent_thread_id.as_deref() == Some(own.id.as_str()))
            });
        let space = match inherited.as_ref().and_then(|own| own.space_id.as_deref()) {
            Some(id) if space.is_none() => self.pacific.spaces().await?.into_iter().find(|s| s.id == id),
            _ => space,
        };
        let harnesses = self.pacific.harnesses_on(Some(&device_id)).await?;
        let harness = match args.harness.as_deref() {
            Some(raw) if is_cloud => {
                let id: HarnessId = parse_enum("harness", raw).map_err(anyhow::Error::msg)?;
                anyhow::ensure!(
                    CLOUD_HARNESSES.contains(&id),
                    "Cloud doesn't run {raw}: it runs the built-in agents only"
                );
                id
            }
            None if is_cloud => own_config
                .as_ref()
                .map(|own| own.harness)
                .filter(|own| threading && CLOUD_HARNESSES.contains(own))
                .unwrap_or(CLOUD_HARNESSES[0]),
            None if let Some(own) = own_config
                .as_ref()
                .map(|own| own.harness)
                .filter(|own| threading && harnesses.iter().any(|h| h.id == *own && h.available())) =>
            {
                own
            }
            Some(raw) => {
                let id: HarnessId = parse_enum("harness", raw).map_err(anyhow::Error::msg)?;
                anyhow::ensure!(
                    harnesses.iter().any(|h| h.id == id && h.available()),
                    "harness {raw} is not available on device {device_id} (see list_harnesses with device)"
                );
                id
            }
            None => default_harness(&harnesses).with_context(|| format!("device {device_id}"))?,
        };
        if let Some(model) = args.model.as_deref().filter(|_| !is_cloud) {
            let models = self.pacific.models_on(harness, Some(&device_id)).await?;
            anyhow::ensure!(
                models.iter().any(|m| m.id == model),
                "model {model:?} is not offered by {harness:?} on device {device_id}; available: {}",
                models
                    .iter()
                    .map(|m| m.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        let model = match args.model.clone() {
            Some(model) => Some(model),
            None if is_cloud => own_model
                .filter(|(own_harness, _)| threading && *own_harness == harness)
                .and_then(|(_, model)| model),
            None => match own_model
                .filter(|(own_harness, _)| *own_harness == harness)
                .and_then(|(_, model)| model)
            {
                Some(inherited) => self
                    .pacific
                    .models_on(harness, Some(&device_id))
                    .await
                    .ok()
                    .filter(|models| models.iter().any(|m| m.id == inherited))
                    .map(|_| inherited),
                None => None,
            },
        };
        let same_model = own_config
            .filter(|own| threading && own.harness == harness && own.model == model);
        let reasoning: Option<ReasoningLevel> = match args.reasoning.as_deref() {
            Some(raw) => Some(parse_enum("reasoning level", raw).map_err(anyhow::Error::msg)?),
            None => same_model.as_ref().and_then(|own| own.reasoning),
        };
        let asked_sandbox: SandboxLevel = match args.sandbox.as_deref() {
            Some(raw) => parse_enum("sandbox", raw).map_err(anyhow::Error::msg)?,
            None => SandboxLevel::WorkspaceWrite,
        };
        let modes = harnesses
            .iter()
            .find(|h| h.id == harness)
            .filter(|_| !is_cloud)
            .map(|info| info.access_modes.as_slice())
            .unwrap_or_default();
        let asked_access: AccessMode = match args.access.as_deref() {
            Some(raw) => parse_enum("access", raw).map_err(anyhow::Error::msg)?,
            None => delegation::inherited_access(ceiling, modes),
        };
        let (sandbox, access, capped) =
            pacific_proto::cap_access((asked_sandbox, asked_access), (sandbox_ceiling, ceiling));
        let capped = capped.then(|| {
            format!(
                "This thread runs {} in a {} sandbox, so the new thread runs with no more: {}, {} sandbox (asked {}, {}).",
                ceiling.label(),
                sandbox_ceiling.label(),
                access.label(),
                sandbox.label(),
                asked_access.label(),
                asked_sandbox.label(),
            )
        });
        if let Some(info) = harnesses.iter().find(|h| h.id == harness).filter(|_| !is_cloud) {
            let modes = &info.access_modes;
            anyhow::ensure!(
                access.is_full_access() || modes.contains(&access),
                "{harness:?} on device {device_id} cannot run {} (accessModes: {})",
                access.label(),
                modes.iter().map(|m| m.label()).collect::<Vec<_>>().join(", ")
            );
            anyhow::ensure!(
                !args.plan || info.supports_plan,
                "{harness:?} on device {device_id} has no plan mode"
            );
        }
        let config = ThreadConfig {
            harness,
            model: model.clone(),
            reasoning,
            unrecognized_reasoning: None,
            unrecognized_sandbox: None,
            model_options: same_model
                .filter(|_| args.reasoning.is_none())
                .map(|own| own.model_options)
                .unwrap_or_default(),
            sandbox,
            access,
            plan: args.plan,
        };
        let given_cwd = args.cwd.as_deref().map(str::trim).filter(|c| !c.is_empty()).map(str::to_owned);
        let git_project = space.as_ref().filter(|s| s.git_detected && !args.cloud && given_cwd.is_none());
        anyhow::ensure!(
            args.worktree != Some(true) || git_project.is_some(),
            "worktree needs a Git project on a device, and no cwd of its own"
        );
        let worktree = git_project
            .filter(|_| args.worktree.unwrap_or(threading))
            .map(|project| pacific_proto::WorktreeSpec {
                repo_path: project.path.clone(),
                base: args
                    .base
                    .as_deref()
                    .map(str::trim)
                    .filter(|base| !base.is_empty())
                    .unwrap_or("HEAD")
                    .to_owned(),
                branch: args.branch.as_deref().map(str::trim).filter(|b| !b.is_empty()).map(str::to_owned),
                space_id: Some(project.id.clone()),
            });

        let thread_id = uuid::Uuid::new_v4().to_string();
        let mut mutate = json!({
            "op": "createChat",
            "chatId": thread_id,
            "deviceId": device_id,
            "config": config,
        });
        if let Some(space) = &space {
            mutate["spaceId"] = json!(space.id);
        }
        if let Some(coordinator) = &coordinator_id {
            mutate["coordinatorId"] = json!(coordinator);
        }
        if let Some(parent) = &parent_thread_id {
            mutate["parentChatId"] = json!(parent);
            mutate["childKind"] = json!(match kind {
                ThreadKind::Side => pacific_proto::ChildKind::Side,
                _ => pacific_proto::ChildKind::Subagent,
            });
            mutate["depth"] = json!(child_depth);
            if let Some(ref root) = root_chat_id {
                mutate["rootChatId"] = json!(root);
            }
        }
        if let Some(iso) = isolation {
            mutate["isolation"] = json!(iso.as_str());
        }
        if let Some(ref stacked) = stacked_on {
            mutate["stackedOn"] = json!(stacked);
        }
        if args.draft {
            mutate["draft"] = json!(true);
        }
        if !labels.is_empty() {
            mutate["labels"] = json!(labels);
        }
        if let Some(branch) = args
            .branch
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
        {
            mutate["branch"] = json!(branch);
        }
        let mut cwd = match &worktree {
            Some(spec) => Some(spec.repo_path.clone()),
            None => given_cwd
                .or_else(|| inherited.as_ref().filter(|_| !args.cloud).and_then(|own| own.cwd.clone())),
        };
        if space.is_none()
            && cwd.is_none()
            && !is_cloud
            && self.pacific.devices().await?.iter().any(|d| {
                d.id == device_id
                    && d.capabilities
                        .iter()
                        .any(|c| c == pacific_proto::capabilities::PROJECTLESS_SCRATCH_V1)
            })
        {
            cwd = Some(pacific_proto::projectless::scratch_cwd(
                &thread_id,
                chrono::Utc::now(),
            ));
        }
        if let Some(cwd) = &cwd {
            mutate["cwd"] = json!(cwd);
        }
        if is_cloud {
            mutate["cloud"] = json!(true);
            if let Some(placement) = args.placement {
                mutate["placement"] = json!(placement);
            }
        }
        let created = self.pacific.mutate(mutate).await?;
        let (device_id, cwd) = if is_cloud {
            (
                created["deviceId"]
                    .as_str()
                    .map(str::to_owned)
                    .context("the engine didn't name the Cloud machine")?,
                created["cwd"].as_str().map(str::to_owned).or(cwd),
            )
        } else {
            (device_id, cwd)
        };
        if let Some(title) = args
            .title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            self.pacific
                .mutate(json!({ "op": "renameChat", "chatId": thread_id, "title": title }))
                .await?;
        }

        Box::pin(self.note_handed(index, &thread_id, args.title.as_deref(), false)).await;

        let signed_out = harnesses
            .iter()
            .find(|h| h.id == harness)
            .is_some_and(|h| h.signed_in == Some(false));
        let mut result = json!({
            "threadId": thread_id,
            "kind": kind,
            "deviceId": device_id,
            "project": space.as_ref().map(|s| json!({ "id": s.id, "name": s.display_name(), "path": s.path })),
            "harness": harness,
            "model": model,
            "reasoning": reasoning,
            "title": args.title,
            "parentThreadId": parent_thread_id,
            "rootChatId": root_chat_id,
            "depth": child_depth,
            "isolation": isolation.map(|i| i.as_str()),
            "stackedOn": stacked_on,
            "draft": args.draft,
            "labels": labels,
        });
        if args.draft {
            result["status"] = json!("draft");
        }
        if let Some(coordinator) = &coordinator_id {
            result["coordinatorId"] = json!(coordinator);
        }
        if let Some(worktree) = &worktree {
            result["worktree"] = json!({ "base": worktree.base });
        }
        if let Some(capped) = &capped {
            result["accessCapped"] = json!(capped);
        }
        if signed_out {
            result["warning"] = json!(format!(
                "{harness:?} does not look signed in on this device, so its first turn may fail. Pick a connected harness (list_harnesses) if it does."
            ));
        }
        if !args.draft
            && let Some(prompt) = args.prompt.filter(|p| !p.trim().is_empty())
        {
            let thread = Thread {
                id: thread_id.clone(),
                device_id: device_id.clone(),
                title: args.title.clone(),
                archived: false,
                cwd: cwd.clone(),
                branch: args.branch.clone(),
                checkout_id: None,
                source_context: None,
                config: Some(config),
                last_message_preview: None,
                last_message_at: None,
                created_at: chrono::Utc::now(),
                harness_session_id: None,
                harness_session_cwd: None,
                harness_session_harness: None,
                parent_thread_id: parent_thread_id.clone(),
                child_kind: match kind {
                    ThreadKind::Side => Some(pacific_proto::ChildKind::Side),
                    ThreadKind::Subagent => Some(pacific_proto::ChildKind::Subagent),
                    ThreadKind::Standalone | ThreadKind::OfSpace => None,
                },
                space_id: space.as_ref().map(|s| s.id.clone()),
                last_seen_at: None,
                room_gen: None,
                sleep: None,
                host_epoch: 0,
                dormant_cloud_device_id: None,
                root_chat_id,
                depth: child_depth,
                tree_path: None,
                isolation,
                stacked_on,
                draft: false,
                labels,
                role: None,
                goal: None,
                coordinator_id: coordinator_id.clone(),
                archived_at: None,
                artifacts: Vec::new(),
                opening: false,
            };
            let wait = args.wait || args.mode == Some(delegation::Mode::Wait);
            let message_id = uuid::Uuid::new_v4().to_string();
            let task =
                Box::pin(self.delegate(&thread, &message_id, wait, args.wake, args.title.as_deref(), false)).await?;
            let delivered =
                Box::pin(self.deliver(&thread, space.as_ref(), &harnesses, None, prompt, "run", message_id, worktree))
                    .await;
            let delivered = self.sent_or_discard(task.as_ref(), delivered).await?;
            result["sent"] = delivered.receipt;
            if let Some(task) = &task {
                task.describe(&mut result, wait);
            }
            let pending = Arc::new(PendingTurn {
                baseline: None,
                start: TurnStart {
                    after_message: Some(delivered.message_id),
                },
            });
            self.pending_turns
                .lock()
                .await
                .insert(thread.id.clone(), pending.clone());
            if wait {
                let turn = self
                    .await_pending_turn(&thread, pending, wait_duration(args.timeout_secs))
                    .await;
                if let Some(task) = &task {
                    self.after_wait(task, turn.as_ref().ok(), &mut result).await;
                }
                result["turn"] = turn?;
            }
        }
        Ok(result)
    }

    async fn read_thread(&self, args: ReadThreadArgs) -> anyhow::Result<Value> {
        self.read_thread_view(meta_harness::ReadViewParams {
            chat_key: &args.thread,
            mode: args.mode.as_deref(),
            question: args.question.as_deref(),
            start: args.start,
            limit: args.limit,
            offset: args.offset,
            role_glob: args.role_glob.as_deref(),
            pattern: args.pattern.as_deref(),
            max_chars_per_message: args.max_chars_per_message,
            include_reasoning: args.include_reasoning,
            include_tools: args.include_tools.unwrap_or(true),
        })
        .await
    }

    async fn send_message(&self, args: SendArgs, index: usize) -> anyhow::Result<Value> {
        let text = args.text.trim();
        if text.is_empty() {
            anyhow::bail!("text is empty");
        }
        let thread = self.pacific.resolve_thread(&args.thread).await?;
        if self.pacific.origin().thread_id.as_deref() == Some(thread.id.as_str()) {
            anyhow::bail!(
                "refusing to send a message to your own thread ({})",
                short(&thread.id)
            );
        }
        let (spaces, sessions) = tokio::try_join!(self.pacific.spaces(), self.pacific.sessions())?;
        let harnesses = if thread.config.is_some() {
            Vec::new()
        } else {
            self.pacific.harnesses_on(Some(&thread.device_id)).await?
        };
        let space = thread
            .space_id
            .as_deref()
            .and_then(|id| spaces.iter().find(|s| s.id == id));
        let baseline = session_for(&sessions, &thread);
        self.ensure_within_reach(&thread, args.peer).await?;
        let delivery_mode = args.delivery.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let (mode, wait) = match args.mode.as_deref() {
            Some("async") => ("auto", false),
            Some("wait") => ("auto", true),
            None | Some("auto") => match delivery_mode {
                Some("followup") => ("queue", args.wait),
                Some("steer" | "inject") => ("steer", args.wait),
                _ => ("auto", args.wait),
            },
            Some(mode) => (mode, args.wait),
        };
        let body = self.attribute(&thread, text).await;
        let mut result = json!({
            "threadId": thread.id,
            "title": thread.title,
        });
        let message_id = uuid::Uuid::new_v4().to_string();
        let child = self.is_delegate(&thread);
        let mut task = if child && mode != "queue" && !args.no_reply {
            self.delegate(
                &thread,
                &message_id,
                wait,
                args.wake,
                thread.title.as_deref(),
                args.urgent,
            )
            .await?
        } else {
            None
        };
        let delivered = self
            .deliver(&thread, space, &harnesses, baseline.as_ref(), body, mode, message_id, None)
            .await;
        let delivered = self.sent_or_discard(task.as_ref(), delivered).await?;
        if child && task.is_none() && !args.no_reply {
            task = self
                .delegate(
                    &thread,
                    &delivered.message_id,
                    wait,
                    args.wake,
                    thread.title.as_deref(),
                    args.urgent,
                )
                .await?;
        }
        Box::pin(self.note_handed(index, &thread.id, None, true)).await;
        let mut receipt = delivered.receipt;
        if let Some(d) = delivery_mode {
            receipt["deliverySemantics"] = json!(d);
        }
        if args.no_reply && child {
            receipt["noReply"] = json!(true);
        }
        if args.urgent && task.is_some() {
            receipt["urgent"] = json!(true);
        }
        result["sent"] = receipt;
        if let Some(task) = &task {
            task.describe(&mut result, wait);
        }
        let pending = Arc::new(PendingTurn {
            baseline,
            start: TurnStart {
                after_message: Some(delivered.message_id),
            },
        });
        self.pending_turns
            .lock()
            .await
            .insert(thread.id.clone(), pending.clone());
        if wait {
            let turn = self
                .await_pending_turn(&thread, pending, wait_duration(args.timeout_secs))
                .await;
            if let Some(task) = &task {
                self.after_wait(task, turn.as_ref().ok(), &mut result).await;
            }
            result["turn"] = turn.unwrap_or_else(|error| {
                json!({
                    "outcome": "unknown",
                    "followError": format!("{error:#}"),
                    "replies": [],
                })
            });
        }
        Ok(result)
    }

    async fn wait_for_turn(&self, args: WaitArgs) -> anyhow::Result<Value> {
        let thread = self.pacific.resolve_thread(&args.thread).await?;
        let pending = self.pending_turns.lock().await.get(&thread.id).cloned();
        let turn = match pending {
            Some(pending) => {
                self.await_pending_turn(&thread, pending, wait_duration(args.timeout_secs))
                    .await?
            }
            None => {
                self.await_turn(
                    &thread,
                    None,
                    false,
                    wait_duration(args.timeout_secs),
                    TurnStart::default(),
                )
                .await?
            }
        };
        self.acknowledge_turn(&thread, &turn).await;
        Ok(json!({ "threadId": thread.id, "title": thread.title, "turn": turn }))
    }

    async fn move_chat(&self, args: MoveChatArgs) -> anyhow::Result<Value> {
        let thread = self.pacific.resolve_thread(&args.thread).await?;
        let target = if matches!(args.target.as_str(), "cloud" | "local") {
            args.target
        } else {
            self.pacific
                .resolve_device_id(Some(&args.target))
                .await
                .unwrap_or(args.target)
        };
        self.pacific
            .call(
                pacific_rpc::methods::MOVE_CHAT_HOST,
                json!({
                    "chatId": thread.id,
                    "target": target,
                    "stopActiveTurn": args.stop_active_turn,
                }),
            )
            .await
    }

    async fn read_terminal(&self, args: ReadTerminalArgs) -> anyhow::Result<Value> {
        let mut params = json!({
            "lines": args.lines.unwrap_or(120).clamp(1, 500),
        });
        if let Some(id) = args.terminal_id.filter(|s| !s.trim().is_empty()) {
            params["terminalId"] = json!(id);
        }
        if let Some(thread_id) = args.thread_id.filter(|s| !s.trim().is_empty()) {
            params["chatId"] = json!(thread_id);
        }
        anyhow::ensure!(
            params.get("terminalId").is_some() || params.get("chatId").is_some(),
            "read_terminal requires terminal_id or thread_id"
        );
        self.pacific
            .call(pacific_rpc::methods::READ_TERMINAL_SCREEN, params)
            .await
    }

    async fn archive_thread(&self, args: ArchiveArgs) -> anyhow::Result<Value> {
        let thread = self.pacific.resolve_thread(&args.thread).await?;
        self.ensure_within_reach(&thread, args.peer).await?;
        let archived = args.archived.unwrap_or(true);
        if archived {
            self.acknowledge_turn(&thread, &json!({ "outcome": "interrupted" })).await;
        }
        self.pacific
            .mutate(json!({ "op": "setChatArchived", "chatId": thread.id, "archived": archived }))
            .await?;
        Ok(json!({ "threadId": thread.id, "title": thread.title, "archived": archived }))
    }

    async fn show_visual(&self, args: ShowVisualArgs) -> anyhow::Result<Value> {
        let thread_id = self
            .pacific
            .origin()
            .thread_id
            .clone()
            .context("show_visual only works from an agent Pacific launched in a thread")?;
        if args.guide {
            return Ok(json!({ "guide": SHOW_VISUAL_GUIDE }));
        }
        if args.script.trim().is_empty() {
            anyhow::bail!("show_visual requires `script` (or pass `guide: true` to read the API reference)");
        }
        if args.title.trim().is_empty() {
            anyhow::bail!("show_visual requires `title`");
        }
        let cwd = self.pacific.origin().cwd.as_deref();
        let assets = read_visual_assets(&args.assets, cwd).await?;
        let shown = self
            .pacific
            .call(
                pacific_rpc::methods::PUBLISH_VISUAL,
                json!({
                    "chatId": thread_id,
                    "title": args.title,
                    "script": args.script,
                    "assets": assets,
                }),
            )
            .await?;
        Ok(json!({
            "visual": shown,
            "message": "Shown to the reader above your reply. Don't mention or describe the visual; reply with only what it doesn't already say.",
        }))
    }

    async fn show_image(&self, args: ShowImageArgs) -> anyhow::Result<Value> {
        use base64::Engine as _;
        use pacific_proto::IMAGE_MAX_BYTES;
        let thread_id = self
            .pacific
            .origin()
            .thread_id
            .clone()
            .context("show_image only works from an agent Pacific launched in a thread")?;
        let cwd = self.pacific.origin().cwd.as_deref();
        let prepared = read_image(&args.path, cwd).await?;
        anyhow::ensure!(
            prepared.bytes.len() <= IMAGE_MAX_BYTES,
            "{} is over {} MB",
            args.path,
            IMAGE_MAX_BYTES / (1024 * 1024)
        );
        anyhow::ensure!(
            prepared.width <= SHOW_IMAGE_MAX_SIDE && prepared.height <= SHOW_IMAGE_MAX_SIDE,
            "{} dimensions ({}x{}) exceed {SHOW_IMAGE_MAX_SIDE}px limit",
            args.path,
            prepared.width,
            prepared.height
        );
        let resized_meta = prepared.resized.then(|| {
            json!({
                "resized": true,
                "width": prepared.width,
                "height": prepared.height,
                "originalWidth": prepared.original_width,
                "originalHeight": prepared.original_height,
            })
        });
        let bytes = prepared.bytes;
        let name = std::path::Path::new(&args.path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "image".into());
        let shown = self
            .pacific
            .call(
                pacific_rpc::methods::PUBLISH_IMAGE,
                json!({
                    "chatId": thread_id,
                    "name": name,
                    "data": base64::engine::general_purpose::STANDARD.encode(bytes),
                }),
            )
            .await?;
        let mut out = json!({
            "image": shown,
            "message": "Shown to the reader above your reply. Don't mention or describe the image; reply with only what it doesn't already show.",
        });
        if let Some(meta) = resized_meta {
            out["imageTransform"] = meta;
        }
        Ok(out)
    }

    async fn wait_on_background(&self, args: WaitOnBackgroundArgs) -> anyhow::Result<Value> {
        let thread_id = self
            .pacific
            .origin()
            .thread_id
            .clone()
            .context("wait_on_background only works from an agent Pacific launched in a thread")?;
        let waiting = args.waiting.unwrap_or(true);
        let marked = self
            .pacific
            .call(
                pacific_rpc::methods::AWAIT_BACKGROUND,
                json!({ "chatId": thread_id, "taskIds": args.task_ids, "waiting": waiting }),
            )
            .await?;
        let none_matched = marked["matched"].as_array().is_none_or(Vec::is_empty);
        let message = if none_matched {
            "None of those are running background tasks of yours now (they may have ended): nothing is waited on."
        } else if waiting {
            "This thread reads as waiting on that work after your turn, until it ends and you're woken."
        } else {
            "No longer waited on."
        };
        Ok(json!({
            "matched": marked["matched"],
            "unmatched": marked["unmatched"],
            "message": message,
        }))
    }

    async fn interrupt_thread(&self, args: ActArgs) -> anyhow::Result<Value> {
        let thread = self.pacific.resolve_thread(&args.thread).await?;
        self.ensure_within_reach(&thread, args.peer).await?;
        let command_id = self
            .pacific
            .queue_command(&thread.id, &SessionCommandPayload::Interrupt {})
            .await?;
        self.acknowledge_turn(&thread, &json!({ "outcome": "interrupted" })).await;
        Ok(json!({ "threadId": thread.id, "commandId": command_id }))
    }

    async fn respond_to_input(&self, args: RespondArgs) -> anyhow::Result<Value> {
        let thread = self.pacific.resolve_thread(&args.thread).await?;
        self.ensure_within_reach(&thread, args.peer).await?;
        let request_id = match args.request_id {
            Some(id) => id,
            None => self
                .pacific
                .window_of(&thread, TranscriptWindow::tail(1))
                .await?
                .info
                .pending_input
                .map(|p| p.request_id)
                .ok_or_else(|| {
                    anyhow::anyhow!("thread {} has no pending question", short(&thread.id))
                })?,
        };
        if args.answers.is_empty() {
            anyhow::bail!("answers is empty");
        }
        let answers = args
            .answers
            .into_iter()
            .map(|a| UserInputAnswer {
                question_id: a.question_id,
                labels: a.labels,
            })
            .collect();
        let command_id = self
            .pacific
            .queue_command(
                &thread.id,
                &SessionCommandPayload::RespondInput {
                    request_id: request_id.clone(),
                    answers,
                },
            )
            .await?;
        Ok(json!({ "threadId": thread.id, "requestId": request_id, "commandId": command_id }))
    }

    async fn attribute(&self, target: &Thread, text: &str) -> String {
        let Some(origin_id) = self.pacific.origin().thread_id.as_deref() else {
            return text.to_owned();
        };
        if origin_id == target.id {
            return text.to_owned();
        }
        let title = match self.pacific.resolve_thread(origin_id).await {
            Ok(thread) => thread.title,
            Err(_) => None,
        };
        let label = match title {
            Some(title) if !title.trim().is_empty() => {
                format!("{} ({})", title.trim(), short(origin_id))
            }
            _ => short(origin_id).to_owned(),
        };
        pacific_proto::agent_messages::agent_message(&label, origin_id, text)
    }

    #[allow(clippy::too_many_arguments)]
    async fn deliver(
        &self,
        thread: &Thread,
        space: Option<&Space>,
        harnesses: &[HarnessInfo],
        session: Option<&Session>,
        text: String,
        mode: &str,
        new_message_id: String,
        worktree: Option<pacific_proto::WorktreeSpec>,
    ) -> anyhow::Result<Delivered> {
        let harness = thread
            .config
            .as_ref()
            .map(|c| c.harness)
            .map_or_else(|| default_harness(harnesses), Ok)?;
        let (status, _) = status_of(session);
        let live = session.map(|s| s.status).unwrap_or(SessionStatus::Idle);
        let chosen = match mode {
            "auto" => match live {
                SessionStatus::Idle | SessionStatus::Errored => "run",
                SessionStatus::Working => "steer",
                SessionStatus::AwaitingInput => anyhow::bail!(
                    "thread {} is waiting for an answer; use respond_to_input (or mode 'queue' to hold this message for after the turn)",
                    short(&thread.id)
                ),
            },
            "run" | "steer" | "queue" => mode,
            other => anyhow::bail!("unknown mode {other:?}; expected auto, run, steer, or queue"),
        };
        let (id, message_id) = match chosen {
            "run" => {
                let config = thread.config.clone();
                let cwd = thread
                    .cwd
                    .clone()
                    .or_else(|| space.map(|s| s.path.clone()))
                    .unwrap_or_else(|| "~".into());
                let request = RunRequest {
                    mcp: None,
                    prompt: text,
                    harness: Some(harness),
                    model: config.as_ref().and_then(|c| c.model.clone()),
                    reasoning: config.as_ref().and_then(|c| c.reasoning),
                    model_options: config
                        .as_ref()
                        .map(|c| c.model_options.clone())
                        .unwrap_or_default(),
                    cwd,
                    sandbox: config
                        .as_ref()
                        .map(|c| c.sandbox)
                        .unwrap_or(SandboxLevel::WorkspaceWrite),
                    auto_approve: false,
                    access: config.as_ref().map(|c| c.access).unwrap_or_default(),
                    plan: config.as_ref().is_some_and(|c| c.plan),
                    code_mode: false,
                    pacific_mcp_only: false,
                    resume: None,
                    attachments: Vec::new(),
                    worktree,
                    env: Default::default(),
                    extra_mcp: Vec::new(),
                    system_instructions: None,
                    disable_native_subagents: false,
                };
                let id = self
                    .pacific
                    .queue_command(
                        &thread.id,
                        &SessionCommandPayload::Run {
                            request,
                            message_id: new_message_id.clone(),
                        },
                    )
                    .await?;
                (id, new_message_id)
            }
            "steer" => {
                let id = self
                    .pacific
                    .queue_command(
                        &thread.id,
                        &SessionCommandPayload::Steer {
                            prompt: text,
                            message_id: Some(new_message_id.clone()),
                        },
                    )
                    .await?;
                (id, new_message_id)
            }
            _ => {
                let id = self.pacific.queue_message(&thread.id, &text).await?;
                (id.clone(), id)
            }
        };
        Ok(Delivered {
            receipt: json!({
                "delivery": chosen,
                "id": id,
                "chatStatusAtSend": status,
            }),
            message_id,
        })
    }

    async fn await_pending_turn(
        &self,
        thread: &Thread,
        pending: Arc<PendingTurn>,
        timeout: Duration,
    ) -> anyhow::Result<Value> {
        let turn = self
            .await_turn(
                thread,
                pending.baseline.as_ref(),
                true,
                timeout,
                pending.start.clone(),
            )
            .await?;
        if turn["timedOut"] == false {
            let mut turns = self.pending_turns.lock().await;
            if turns
                .get(&thread.id)
                .is_some_and(|p| Arc::ptr_eq(p, &pending))
            {
                turns.remove(&thread.id);
            }
        }
        Ok(turn)
    }

    async fn await_turn(
        &self,
        thread: &Thread,
        baseline: Option<&Session>,
        expect_turn: bool,
        timeout: Duration,
        start: TurnStart,
    ) -> anyhow::Result<Value> {
        let _wait_guard = self.enter_blocking_wait();
        let deadline = Instant::now() + timeout;
        let (mut outcome, session) = self
            .pacific
            .wait_for_turn(thread, baseline, expect_turn, timeout)
            .await?;
        let mut pending_input = None;
        let mut replies: Vec<RenderedMessage> = Vec::new();
        let mut follow = None;
        let mut transcript_error: Option<String> = None;
        let mut failing_since: Option<Instant> = None;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                if outcome == TurnOutcome::Completed && expect_turn && transcript_error.is_none() {
                    outcome = TurnOutcome::TimedOut;
                }
                break;
            }
            let next = tokio::time::timeout(remaining, async {
                if follow.is_none() {
                    follow = Some(
                        self.pacific
                            .follow_transcript(&thread.id, Some(&thread.device_id), start.window())
                            .await?,
                    );
                }
                match follow.as_mut() {
                    Some(follow) => follow.next().await,
                    None => Ok(()),
                }
            })
            .await;
            match next {
                Err(_) => continue,
                Ok(Err(error)) => {
                    if follow.take().is_some_and(|f: TranscriptFollow| f.opened()) {
                        tokio::time::sleep(Duration::from_millis(300).min(remaining)).await;
                        continue;
                    }
                    transcript_error = Some(format!("{error:#}"));
                    let since = *failing_since.get_or_insert_with(Instant::now);
                    if !expect_turn
                        || outcome != TurnOutcome::Completed
                        || since.elapsed() >= FOLLOW_GRACE
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(300).min(remaining)).await;
                    continue;
                }
                Ok(Ok(())) => {
                    transcript_error = None;
                    failing_since = None;
                }
            }
            let Some(view) = follow.as_ref().map(|f| f.view()) else {
                continue;
            };
            pending_input = view.info.pending_input.map(|p| json!(p));
            replies = render_entries(&view.entries, RenderOptions::default())
                .into_iter()
                .filter(|m| m.role == pacific_doc::MessageRole::Assistant)
                .collect();
            if !expect_turn
                || outcome != TurnOutcome::Completed
                || replies
                    .iter()
                    .any(|m| m.status != Some(pacific_doc::MessageStatus::Streaming))
            {
                break;
            }
        }
        let now = chrono::Utc::now();
        let status = pacific_proto::view::display_status(thread, session.as_ref(), now);
        let stale = session
            .as_ref()
            .is_some_and(|s| pacific_proto::view::session_stale(s, now));
        let mut turn = json!({
            "outcome": outcome,
            "status": status,
            "sessionStatus": session.as_ref().map(|s| s.status),
            "lastTurnOutcome": session.as_ref().and_then(|s| s.last_turn_outcome),
            "statusStale": stale,
            "terminalActivity": session.as_ref().and_then(|s| s.terminal_activity.as_ref()),
            "timedOut": outcome == TurnOutcome::TimedOut,
            "pendingInput": if stale { None } else { pending_input },
            "replies": replies,
        });
        if let Some(error) = transcript_error {
            turn["transcriptError"] = json!(error);
        }
        Ok(turn)
    }
}

fn default_harness(harnesses: &[HarnessInfo]) -> anyhow::Result<HarnessId> {
    let real = |h: &&HarnessInfo| h.id != HarnessId::Mock;
    harnesses
        .iter()
        .find(|h| h.id == HarnessId::ClaudeCode && h.connected())
        .or_else(|| harnesses.iter().filter(real).find(|h| h.connected()))
        .or_else(|| {
            harnesses
                .iter()
                .find(|h| h.id == HarnessId::ClaudeCode && h.available())
        })
        .or_else(|| {
            harnesses
                .iter()
                .find(|h| h.available() && h.id != HarnessId::Mock)
        })
        .map(|h| h.id)
        .ok_or_else(|| {
            anyhow::anyhow!("no harness is available on this device (see list_harnesses)")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pacific::Origin;
    use async_trait::async_trait;
    use futures::StreamExt;
    use std::sync::Mutex;
    use pacific_rpc::{RpcError, RpcReply, RpcService, memory_client, methods};

    #[derive(Default)]
    struct World {
        writes: Mutex<Vec<(String, Value)>>,
        handed: Mutex<Vec<Value>>,
        dispatch_barrier: Option<tokio::sync::Barrier>,
        beta_parent: Option<String>,
        deep: bool,
        accounts: Option<Value>,
        remote_accounts: Option<Value>,
        beta_remote: bool,
        remote_dark: bool,
        extra_threads: Vec<Value>,
        catalog_error: Option<&'static str>,
        reads: Mutex<Vec<(String, Value)>>,
        stats: Option<Value>,
    }

    fn stream(item: Value) -> RpcReply {
        RpcReply::Stream(futures::stream::iter(vec![item]).boxed())
    }

    #[async_trait]
    impl RpcService for World {
        async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
            if matches!(
                method,
                methods::LIST_HARNESSES | methods::LIST_MODELS | methods::LIST_AGENT_ACCOUNTS
            ) {
                self.reads
                    .lock()
                    .unwrap()
                    .push((method.into(), params.clone()));
                if self.catalog_error == Some(method) {
                    return Err(RpcError::Failed("catalog unavailable".into()));
                }
            }
            let remote = params["targetDeviceId"] == "dev-remote";
            if remote && self.remote_dark && method != methods::LIST_HARNESSES {
                self.reads
                    .lock()
                    .unwrap()
                    .push((method.into(), params.clone()));
                return Err(RpcError::Transport(
                    "peer dev-remote: device is offline (no recent presence)".into(),
                ));
            }
            Ok(match method {
                methods::LOCAL_DEVICE => RpcReply::Value(json!({ "deviceId": "dev-local" })),
                methods::ENGINE_INFO => RpcReply::Value(json!({
                    "deviceId": "dev-local", "workspaceScope": "local"
                })),
                methods::WATCH_DEVICES => stream(json!([{
                    "id": "dev-local", "name": "Laptop", "platform": "linux",
                    "lastSeenAt": null
                }, {"id": "dev-remote", "name": "Worker", "platform": "linux", "lastSeenAt": null}])),
                methods::WATCH_SPACES => stream(json!([{
                    "id": "space-1", "deviceId": "dev-local", "path": "/repo/comet",
                    "gitDetected": true, "createdAt": "2026-09-01T00:00:00Z"
                }, {
                    "id": "space-remote", "deviceId": "dev-remote", "path": "/repo/comet",
                    "gitDetected": true, "createdAt": "2026-09-01T00:00:00Z"
                }, {
                    "id": "space-unique", "deviceId": "dev-remote", "path": "/repo/unique",
                    "gitDetected": true, "createdAt": "2026-09-01T00:00:00Z"
                }])),
                methods::WATCH_THREADS => {
                    let mut threads = json!([
                    {
                        "id": "thread-alpha-1", "deviceId": "dev-local", "title": "Alpha",
                        "archived": false, "spaceId": "space-1",
                        "config": { "harness": "claude-code", "model": "opus", "reasoning": null, "sandbox": "workspace-write" },
                        "createdAt": "2026-09-01T00:00:00Z"
                    },
                    {
                        "id": "thread-beta-2", "deviceId": if self.beta_remote { "dev-remote" } else { "dev-local" }, "title": "Beta",
                        "parentChatId": self.beta_parent,
                        "archived": false, "spaceId": "space-1",
                        "createdAt": "2026-09-02T00:00:00Z"
                    }
                    ]);
                    if self.deep {
                        for (id, title, parent) in [
                            ("thread-gamma-3", "Gamma", "thread-beta-2"),
                            ("thread-delta-4", "Delta", "thread-gamma-3"),
                        ] {
                            threads.as_array_mut().unwrap().push(json!({
                                "id": id, "deviceId": "dev-local", "title": title,
                                "parentChatId": parent, "archived": false, "spaceId": "space-1",
                                "createdAt": "2026-09-03T00:00:00Z"
                            }));
                        }
                    }
                    threads
                        .as_array_mut()
                        .unwrap()
                        .extend(self.extra_threads.clone());
                    stream(threads)
                }
                methods::LIST_AGENT_ACCOUNTS if remote && self.remote_accounts.is_some() => {
                    RpcReply::Value(self.remote_accounts.clone().unwrap())
                }
                methods::LIST_AGENT_ACCOUNTS if self.accounts.is_some() && !remote => {
                    RpcReply::Value(self.accounts.clone().unwrap())
                }
                methods::WATCH_SESSIONS => stream(json!([])),
                methods::REGISTER_DELEGATED_TASK => {
                    self.writes.lock().unwrap().push((method.into(), params.clone()));
                    RpcReply::Value(json!({
                        "taskId": format!("task-{}", params["childChatId"].as_str().unwrap()),
                        "parentChatId": params["chatId"], "parentTurnId": "turn",
                        "childChatId": params["childChatId"], "targetDeviceId": "dev-local",
                        "messageId": params["messageId"], "harness": "claude-code", "title": "T",
                        "mode": params["mode"], "status": "queued",
                        "createdAt": "2026-09-01T00:00:00Z", "updatedAt": "2026-09-01T00:00:00Z",
                    }))
                }
                methods::NOTE_HANDED => {
                    self.handed.lock().unwrap().push(params.clone());
                    RpcReply::Value(json!({ "ok": true }))
                }
                methods::UPDATE_DELEGATED_TASK => {
                    self.writes.lock().unwrap().push((method.into(), params.clone()));
                    RpcReply::Value(json!({ "ok": params["taskId"] != "nope" }))
                }
                methods::LIST_DELEGATED_TASKS => RpcReply::Value(json!([{
                    "taskId": "t1", "parentChatId": "thread-alpha-1", "parentTurnId": "turn",
                    "childChatId": "thread-beta-2", "targetDeviceId": "dev-remote", "messageId": "m",
                    "harness": "codex", "title": "Beta", "mode": "async", "status": "running",
                    "createdAt": "2026-09-01T00:00:00Z", "updatedAt": "2026-09-01T00:00:00Z",
                    "cohort": "open", "unreachable": true,
                }])),
                methods::LIST_HARNESSES if remote => RpcReply::Value(json!([
                    {"id":"codex", "name":"Remote Codex", "installed":true},
                    {"id":"cursor", "name":"Disabled Cursor", "installed":true, "enabled":false}
                ])),
                methods::LIST_HARNESSES => RpcReply::Value(json!([
                    { "id": "claude-code", "name": "Claude Code", "supportsSteering": true,
                      "steeringMode": "step-boundary", "reasoningLevels": [], "installed": true, "enabled": true,
                      "accessModes": ["supervised", "auto-accept-edits", "full-access"], "supportsPlan": true },
                    { "id": "codex", "name": "Codex", "supportsSteering": true,
                      "steeringMode": "turn-boundary", "reasoningLevels": [], "installed": false, "enabled": true }
                ])),
                methods::LIST_MODELS if remote => RpcReply::Value(json!([
                    {"id":"remote-model", "label":"Remote model"}
                ])),
                methods::LIST_MODELS => RpcReply::Value(json!([
                    { "id": "opus", "label": "Opus" }, { "id": "sonnet", "label": "Sonnet" }
                ])),
                methods::WATCH_DOC_MESSAGES => stream(json!({ "reset": [
                    { "id": "u1", "role": "user", "createdAt": 1, "deviceId": "dev-local",
                      "parts": [{ "kind": "text", "id": "t", "text": "hi" }] },
                    { "id": "a1", "role": "assistant", "createdAt": 2, "deviceId": "dev-local",
                      "status": "complete",
                      "parts": [{ "kind": "text", "id": "t", "text": "hello back" }] }
                ]})),
                methods::PUBLISH_VISUAL => {
                    self.writes
                        .lock()
                        .unwrap()
                        .push((method.to_owned(), params.clone()));
                    RpcReply::Value(json!({ "id": "v:1", "title": params["title"] }))
                }
                methods::PUBLISH_IMAGE => {
                    self.writes
                        .lock()
                        .unwrap()
                        .push((method.to_owned(), params.clone()));
                    RpcReply::Value(json!({ "id": "img:1", "name": params["name"] }))
                }
                methods::MUTATE | methods::QUEUE_COMMAND | methods::QUEUE_MESSAGE => {
                    let cloud_create = method == methods::MUTATE
                        && params["op"] == "createChat"
                        && params["cloud"] == true;
                    self.writes
                        .lock()
                        .unwrap()
                        .push((method.to_owned(), params));
                    if cloud_create {
                        return Ok(RpcReply::Value(json!({
                            "ok": true, "deviceId": "cloud-child", "cwd": "/home/user/app",
                        })));
                    }
                    if method == methods::QUEUE_COMMAND
                        && let Some(barrier) = &self.dispatch_barrier
                    {
                        barrier.wait().await;
                    }
                    RpcReply::Value(json!({ "commandId": "cmd-1", "id": "q-1" }))
                }
                methods::REPLY | methods::STAY_SILENT => {
                    self.writes.lock().unwrap().push((method.to_owned(), params));
                    RpcReply::Value(json!({ "id": "reply:1" }))
                }
                methods::REACT => {
                    self.writes.lock().unwrap().push((method.to_owned(), params));
                    RpcReply::Value(json!({ "reacted": true, "messageId": "m-1", "emoji": "🙌" }))
                }
                methods::SAVE_ARTIFACT | methods::READ_ARTIFACT => {
                    self.writes.lock().unwrap().push((method.to_owned(), params));
                    RpcReply::Value(json!({ "id": "dddd4444", "title": "T", "text": "# T" }))
                }
                methods::DEVICE_STATS if self.stats.is_some() => {
                    self.reads
                        .lock()
                        .unwrap()
                        .push((method.into(), params.clone()));
                    RpcReply::Value(self.stats.clone().unwrap_or_default())
                }
                other => return Err(RpcError::UnknownMethod(other.into())),
            })
        }
    }

    fn tools(world: Arc<World>, origin: Origin) -> Tools {
        let client = memory_client(world);
        Tools::new(Arc::new(Pacific::with_client(client, origin)))
    }

    #[tokio::test]
    async fn catalog_is_well_formed() {
        let defs = catalog();
        let mut names: Vec<&str> = defs.iter().map(|d| d.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), defs.len(), "tool names must be unique");
        for def in &defs {
            assert_eq!(def.input_schema["type"], "object", "{}", def.name);
            assert!(!def.description.is_empty());
        }
    }

    #[tokio::test]
    async fn device_stats_asks_the_chosen_device_and_names_it() {
        let def = catalog().into_iter().find(|d| d.name == DEVICE_STATS).expect("listed");
        assert_eq!(def.input_schema["properties"]["device"]["type"], "string");
        assert!(def.input_schema.get("required").is_none(), "device is optional");

        let stats = json!({
            "os": { "name": "Darwin", "arch": "arm64" },
            "memory": { "totalBytes": 34359738368u64, "availableBytes": null },
            "pacific": { "engineVersion": "0.2.139" }
        });
        let world = Arc::new(World { stats: Some(stats.clone()), ..Default::default() });
        let tools = tools(world.clone(), Origin::default());
        assert!(tools.has(DEVICE_STATS));

        let local = tools.call(DEVICE_STATS, json!({})).await.unwrap();
        assert_eq!(local["device"], json!({ "id": "dev-local", "name": "Laptop", "local": true }));
        assert_eq!(local["stats"], stats, "the report passes through as is, nulls kept");
        let remote = tools.call(DEVICE_STATS, json!({ "device": "worker" })).await.unwrap();
        assert_eq!(remote["device"], json!({ "id": "dev-remote", "name": "Worker", "local": false }));
        let reads = world.reads.lock().unwrap().clone();
        let targets: Vec<&Value> = reads
            .iter()
            .filter(|(m, _)| m == methods::DEVICE_STATS)
            .map(|(_, p)| &p["targetDeviceId"])
            .collect();
        assert_eq!(targets, [&Value::Null, &json!("dev-remote")]);

        let error = tools.call(DEVICE_STATS, json!({ "device": "someone-elses" })).await.unwrap_err();
        assert!(error.contains("no device matches"), "{error}");
        assert_eq!(world.reads.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn device_stats_says_when_a_device_is_away_or_this_engine_is_old() {
        let dark = Arc::new(World { stats: Some(json!({})), remote_dark: true, ..Default::default() });
        let error = tools(dark, Origin::default())
            .call(DEVICE_STATS, json!({ "device": "dev-remote" }))
            .await
            .unwrap_err();
        assert!(error.contains("offline"), "{error}");

        let old = Arc::new(World::default());
        let error = tools(old, Origin::default()).call(DEVICE_STATS, json!({})).await.unwrap_err();
        assert!(error.contains("too old to report stats"), "{error}");
    }

    #[test]
    fn the_show_visual_example_passes_its_own_check() {
        let start = SHOW_VISUAL_GUIDE.find("local s = ui.state").unwrap();
        let end = start
            + SHOW_VISUAL_GUIDE[start..]
                .find("\n\nPacific runs the script")
                .unwrap();
        let report = pacific_visual::check(&SHOW_VISUAL_GUIDE[start..end], 1).unwrap();
        assert_eq!(report.interactions, 2, "both tabs");
    }

    #[tokio::test]
    async fn show_visual_is_offered_only_inside_a_thread() {
        let world = Arc::new(World::default());
        let outside = tools(world.clone(), Origin::default());
        assert!(!outside.has("show_visual"));
        assert!(
            outside
                .call(
                    "show_visual",
                    json!({ "script": "return ui.text 'x'", "title": "x" })
                )
                .await
                .is_err()
        );

        let inside = tools(
            world.clone(),
            Origin {
                thread_id: Some("thread-alpha-1".into()),
                device_id: Some("dev-local".into()),
                ..Default::default()
            },
        );
        assert!(inside.has("show_visual"));
        for name in pacific_visual::TOKEN_NAMES {
            assert!(SHOW_VISUAL_GUIDE.contains(name), "{name}");
        }
        let guide = inside
            .call("show_visual", json!({ "guide": true }))
            .await
            .unwrap();
        assert_eq!(guide["guide"], SHOW_VISUAL_GUIDE);
        let total_bytes = serde_json::to_vec(&inside.list_all().await).unwrap().len();
        assert!(
            total_bytes < 48_000,
            "pacific tools/list payload is {total_bytes} bytes — keep under 48 KB for eager-budget headroom"
        );
        let shown = inside
            .call(
                "show_visual",
                json!({ "script": "return ui.text 'chart'", "title": "Chart" }),
            )
            .await
            .unwrap();
        assert_eq!(shown["visual"]["title"], "Chart");
        let writes = world.writes.lock().unwrap();
        let (method, params) = writes.last().unwrap();
        assert_eq!(method, methods::PUBLISH_VISUAL);
        assert_eq!(params["chatId"], "thread-alpha-1");
        assert_eq!(params["script"], "return ui.text 'chart'");
    }

    #[tokio::test]
    async fn show_image_sends_the_file_only_from_inside_a_thread() {
        use base64::Engine as _;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("before.png");
        let mut fixture_png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::ImageBuffer::from_pixel(
            1,
            1,
            image::Rgba([255, 0, 0, 255]),
        ))
        .write_to(&mut fixture_png, image::ImageFormat::Png)
        .unwrap();
        let fixture_bytes = fixture_png.into_inner();
        std::fs::write(&file, &fixture_bytes).unwrap();
        let path = file.to_string_lossy().into_owned();
        let world = Arc::new(World::default());
        let outside = tools(world.clone(), Origin::default());
        assert!(!outside.has("show_image"));
        assert!(!outside.has("wait_on_background"), "a wait is a thread's agent's to say");
        assert!(
            outside
                .call("show_image", json!({ "path": path }))
                .await
                .is_err()
        );

        let inside = tools(
            world.clone(),
            Origin {
                thread_id: Some("thread-alpha-1".into()),
                device_id: Some("dev-local".into()),
                ..Default::default()
            },
        );
        assert!(inside.has("show_image"));
        assert!(!inside.has("wait_on_background"));
        let shown = inside
            .call("show_image", json!({ "path": path }))
            .await
            .unwrap();
        assert_eq!(shown["image"]["name"], "before.png");
        {
            let writes = world.writes.lock().unwrap();
            let (method, params) = writes.last().unwrap();
            assert_eq!(method, methods::PUBLISH_IMAGE);
            assert_eq!(params["chatId"], "thread-alpha-1");
            let data = base64::engine::general_purpose::STANDARD
                .decode(params["data"].as_str().unwrap())
                .unwrap();
            assert_eq!(data, fixture_bytes);
        }

        let missing = inside
            .call("show_image", json!({ "path": "/nonexistent/shot.png" }))
            .await
            .unwrap_err();
        assert!(
            missing.contains("can't read /nonexistent/shot.png"),
            "{missing}"
        );
        let huge = dir.path().join("huge.png");
        std::fs::File::create(&huge)
            .unwrap()
            .set_len(pacific_proto::IMAGE_MAX_BYTES as u64 + 1)
            .unwrap();
        let error = inside
            .call("show_image", json!({ "path": huge.to_string_lossy() }))
            .await
            .unwrap_err();
        assert!(error.contains("over 10 MB"), "{error}");
        assert_eq!(
            world.writes.lock().unwrap().len(),
            1,
            "nothing else was sent"
        );
    }

    #[tokio::test]
    async fn list_and_read_threads() {
        let world = Arc::new(World::default());
        let tools = tools(world, Origin::default());
        let listed = tools.call("list_threads", json!({})).await.unwrap();
        assert_eq!(listed["total"], 2);
        assert_eq!(listed["threads"][0]["title"], "Beta");
        assert_eq!(listed["threads"][1]["project"]["name"], "comet");
        assert_eq!(listed["threads"][1]["status"], "idle");

        let read = tools
            .call("read_thread", json!({ "thread": "alpha" }))
            .await
            .unwrap();
        assert_eq!(read["total"], 2);
        assert_eq!(read["messages"][1]["text"], "hello back");

        let read = tools
            .call("read_thread", json!({ "thread": "thread-alpha", "limit": 1 }))
            .await
            .unwrap();
        assert_eq!(read["returned"], 1);
        assert_eq!(read["olderRemaining"], 1);
        assert_eq!(read["messages"][0]["id"], "a1");
    }

    #[tokio::test]
    async fn a_tool_called_by_its_name_from_before_threads_answers_as_it_did() {
        let tools = tools(Arc::new(World::default()), Origin::default());
        let listed = tools.call("list_chats", json!({})).await.unwrap();
        let now = tools.call("list_threads", json!({})).await.unwrap();
        assert_eq!(listed["chats"].as_array().unwrap().len(), now["threads"].as_array().unwrap().len());
        assert_eq!(listed["chats"][0]["id"], now["threads"][0]["id"]);
        assert!(listed.get("threads").is_none() && now.get("chats").is_none());
        let one = tools.call("get_chat", json!({ "chat": "Beta" })).await.unwrap();
        assert_eq!(one["id"], tools.call("get_thread", json!({ "thread": "Beta" })).await.unwrap()["id"]);
        assert!(tools.list().iter().all(|t| !t.name.contains("chat")));
    }

    #[tokio::test]
    async fn send_attributes_and_refuses_self() {
        let world = Arc::new(World::default());
        let tools = tools(
            world.clone(),
            Origin {
                thread_id: Some("thread-beta-2".into()),
                device_id: Some("dev-local".into()),
                ..Default::default()
            },
        );
        let err = tools
            .call("send_message", json!({ "thread": "beta", "text": "loop" }))
            .await
            .unwrap_err();
        assert!(err.contains("own thread"), "{err}");

        let sent = tools
            .call(
                "send_message",
                json!({ "thread": "alpha", "text": "please review" }),
            )
            .await
            .unwrap();
        assert_eq!(sent["sent"]["delivery"], "run");
        let writes = world.writes.lock().unwrap();
        let (method, params) = writes.last().expect("a queued command");
        assert_eq!(method, methods::QUEUE_COMMAND);
        assert_eq!(params["chatId"], "thread-alpha-1");
        assert_eq!(params["command"]["kind"], "run");
        let prompt = params["command"]["request"]["prompt"].as_str().unwrap();
        assert!(
            prompt.starts_with("[Message from Pacific chat Beta (thread-b)"),
            "{prompt}"
        );
        assert!(prompt.ends_with("please review"));
        assert!(prompt.contains("tool, chat thread-beta-2.]"), "{prompt}");
        assert_eq!(params["command"]["request"]["cwd"], "/repo/comet");
        assert_eq!(params["command"]["request"]["harness"], "claude-code");
        assert_eq!(params["command"]["request"]["model"], "opus");
    }

    #[tokio::test]
    async fn replies_use_the_full_id_with_multiple_voice_orchestrators() {
        let first = "voice-orchestrator-11111111-1111-4111-8111-111111111111";
        let second = "voice-orchestrator-22222222-2222-4222-8222-222222222222";
        let world = Arc::new(World {
            extra_threads: [first, second]
                .into_iter()
                .map(|id| {
                    json!({
                        "id": id, "deviceId": "dev-local", "title": "Voice session",
                        "archived": false, "createdAt": "2026-10-01T00:00:00Z"
                    })
                })
                .collect(),
            ..Default::default()
        });
        let orchestrator = tools(
            world.clone(),
            Origin {
                thread_id: Some(second.into()),
                device_id: None,
                ..Default::default()
            },
        );
        let error = orchestrator
            .pacific
            .resolve_thread("voice-or")
            .await
            .unwrap_err();
        assert!(error.to_string().contains("2 threads start with"), "{error}");
        orchestrator
            .call(
                "send_message",
                json!({
                    "thread": "alpha", "text": "please review"
                }),
            )
            .await
            .unwrap();
        let reply_id = {
            let writes = world.writes.lock().unwrap();
            let prompt = writes.last().unwrap().1["command"]["request"]["prompt"]
                .as_str()
                .unwrap();
            prompt
                .split_once("tool, chat ")
                .unwrap()
                .1
                .split_once(".]\n\n")
                .unwrap()
                .0
                .to_owned()
        };
        assert_eq!(reply_id, second);
        let worker = tools(
            world.clone(),
            Origin {
                thread_id: Some("thread-alpha-1".into()),
                device_id: None,
                ..Default::default()
            },
        );
        worker
            .call(
                "send_message",
                json!({
                    "thread": reply_id, "text": "review complete"
                }),
            )
            .await
            .unwrap();
        let writes = world.writes.lock().unwrap();
        assert_eq!(writes.last().unwrap().1["chatId"], second);
    }

    #[tokio::test]
    async fn auto_steers_busy_threads_even_at_turn_boundaries_or_after_long_quiet_tools() {
        let world = Arc::new(World::default());
        let tools = tools(world.clone(), Origin::default());
        let threads = tools.pacific.threads().await.unwrap();
        let session = Session {
            thread_id: threads[0].id.clone(),
            device_id: "dev-local".into(),
            status: SessionStatus::Working,
            started_at: None,
            updated_at: chrono::Utc::now() - chrono::Duration::minutes(10),
            last_completed_turn: None,
            last_turn_outcome: None,
            terminal_activity: None,
            running_subagents: 0,
            background_tasks: Vec::new(),
            waiting: None,
            blocked_on_wait: false,
        };
        let sent = tools
            .deliver(
                &threads[0],
                None,
                &[],
                Some(&session),
                "follow up".into(),
                "auto",
                "m1".into(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(sent.receipt["delivery"], "steer");
        let writes = world.writes.lock().unwrap();
        assert_eq!(writes.len(), 1);
        assert_eq!(writes[0].0, methods::QUEUE_COMMAND);
        assert_eq!(writes[0].1["command"]["kind"], "steer");
    }

    #[tokio::test]
    async fn create_thread_writes_the_row_and_validates_model() {
        let world = Arc::new(World::default());
        let tools = tools(world.clone(), Origin::default());
        let err = tools
            .call(
                "create_thread",
                json!({ "project": "space-1", "model": "nope" }),
            )
            .await
            .unwrap_err();
        assert!(err.contains("not offered"), "{err}");

        let created = tools
            .call(
                "create_thread",
                json!({ "project": "space-1", "model": "sonnet", "title": "Review", "prompt": "go" }),
            )
            .await
            .unwrap();
        let thread_id = created["threadId"].as_str().unwrap().to_owned();
        let writes = world.writes.lock().unwrap();
        assert_eq!(writes.len(), 3, "createChat, renameChat, run");
        assert_eq!(writes[0].1["op"], "createChat");
        assert_eq!(writes[0].1["chatId"], thread_id);
        assert_eq!(writes[0].1["spaceId"], "space-1");
        assert!(
            writes[0].1.get("parentChatId").is_none(),
            "no origin, no parent"
        );
        assert_eq!(writes[0].1["config"]["harness"], "claude-code");
        assert_eq!(writes[0].1["config"]["model"], "sonnet");
        assert_eq!(writes[1].1["op"], "renameChat");
        assert_eq!(writes[2].0, methods::QUEUE_COMMAND);
        assert_eq!(writes[2].1["command"]["request"]["prompt"], "go");
    }

    #[tokio::test]
    async fn create_thread_records_the_origin_as_parent() {
        let world = Arc::new(World::default());
        let tools = tools(
            world.clone(),
            Origin {
                thread_id: Some("thread-beta-2".into()),
                device_id: None,
                ..Default::default()
            },
        );
        let created = tools
            .call("create_thread", json!({ "project": "space-1" }))
            .await
            .unwrap();
        assert_eq!(created["parentThreadId"], "thread-beta-2");
        assert_eq!(
            world.writes.lock().unwrap()[0].1["parentChatId"],
            "thread-beta-2"
        );

        let created = tools
            .call(
                "create_thread",
                json!({ "project": "space-1", "parent": "Alpha" }),
            )
            .await
            .unwrap();
        assert_eq!(created["parentThreadId"], "thread-alpha-1");
        let err = tools
            .call(
                "create_thread",
                json!({ "project": "space-1", "parent": "nope" }),
            )
            .await
            .unwrap_err();
        assert!(err.contains("no thread matches"), "{err}");
    }

    fn parent_tools(world: &Arc<World>, thread: &str) -> Tools {
        tools(
            world.clone(),
            Origin {
                thread_id: Some(thread.into()),
                device_id: Some("dev-local".into()),
                delegation: Delegation::Parent,
                ..Default::default()
            },
        )
    }

    fn methods_written(world: &World) -> Vec<String> {
        world.writes.lock().unwrap().iter().map(|(m, _)| m.clone()).collect()
    }

    #[tokio::test]
    async fn a_delegated_thread_returns_at_once_and_is_recorded_before_its_prompt_goes() {
        let world = Arc::new(World::default());
        let tools = parent_tools(&world, "thread-alpha-1");
        let made = tools
            .call("create_thread", json!({ "prompt": "do it", "title": "Parser", "wake": "all" }))
            .await
            .unwrap();
        let child = made["threadId"].as_str().unwrap();
        assert_eq!(made["taskId"], format!("task-{child}"));
        assert_eq!(made["status"], "running");
        assert!(made.get("turn").is_none());
        let writes = world.writes.lock().unwrap().clone();
        let at = |method: &str| writes.iter().position(|(m, _)| m == method).unwrap();
        assert!(at(methods::REGISTER_DELEGATED_TASK) < at(methods::QUEUE_COMMAND));
        let (_, registered) = &writes[at(methods::REGISTER_DELEGATED_TASK)];
        let (_, sent) = &writes[at(methods::QUEUE_COMMAND)];
        assert_eq!(registered["chatId"], "thread-alpha-1");
        assert_eq!(registered["mode"], "async");
        assert_eq!(registered["completionWake"], "settledOnly");
        assert_eq!(registered["messageId"], sent["command"]["messageId"]);
    }

    #[tokio::test]
    async fn a_delegate_works_in_its_parents_folder_unless_told_where() {
        let world = Arc::new(World {
            extra_threads: vec![json!({
                "id": "thread-tree-7", "deviceId": "dev-local", "title": "Tree", "archived": false,
                "spaceId": "space-1", "cwd": "/repo/comet-worktree", "createdAt": "2026-09-01T00:00:00Z",
                "config": { "harness": "claude-code", "model": null, "reasoning": null, "sandbox": "workspace-write" },
            })],
            ..Default::default()
        });
        let tools = parent_tools(&world, "thread-tree-7");
        let made = |args: Value| {
            let (tools, world) = (&tools, world.clone());
            async move {
                tools.call("create_thread", args).await.unwrap();
                let writes = world.writes.lock().unwrap();
                writes
                    .iter()
                    .rev()
                    .find(|(m, p)| m == methods::MUTATE && p["op"] == "createChat")
                    .unwrap()
                    .1
                    .clone()
            }
        };
        let here = made(json!({ "title": "x" })).await;
        assert_eq!((here["spaceId"].as_str(), here["cwd"].as_str()), (Some("space-1"), Some("/repo/comet-worktree")));
        let elsewhere = made(json!({ "title": "x", "cwd": "/tmp/y" })).await;
        assert_eq!(elsewhere["cwd"], "/tmp/y");
        let remote = made(json!({ "title": "x", "device": "dev-remote", "harness": "codex" })).await;
        assert!(remote.get("spaceId").is_none() && remote["cwd"] != "/repo/comet-worktree", "{remote}");
        let alone = made(json!({ "title": "x", "kind": "standalone" })).await;
        assert!(alone.get("spaceId").is_none(), "{alone}");
    }

    fn space_world() -> Arc<World> {
        let config = json!({ "harness": "claude-code", "model": "opus", "reasoning": "high", "sandbox": "workspace-write" });
        Arc::new(World {
            extra_threads: vec![
                json!({ "id": "space-thread", "deviceId": "dev-local", "title": "Importer", "archived": false,
                    "spaceId": "space-1", "cwd": "/repo/comet", "createdAt": "2026-09-01T00:00:00Z", "config": config,
                    "role": "coordinator", "goal": "Ship it",
                    "artifacts": [{ "id": "aaaa1111", "title": "Plan", "at": "2026-09-02T00:00:00Z" }] }),
                json!({ "id": "thread-one", "deviceId": "dev-remote", "title": "Parser", "archived": false,
                    "spaceId": "space-remote", "createdAt": "2026-09-01T00:00:00Z", "config": config,
                    "coordinatorId": "space-thread",
                    "artifacts": [{ "id": "bbbb2222", "title": "Findings", "at": "2026-09-03T00:00:00Z" }] }),
                json!({ "id": "stranger", "deviceId": "dev-local", "title": "Stranger", "archived": false,
                    "createdAt": "2026-09-01T00:00:00Z", "config": config,
                    "artifacts": [{ "id": "cccc3333", "title": "Private", "at": "2026-09-04T00:00:00Z" }] }),
            ],
            ..Default::default()
        })
    }

    fn space_tools(world: &Arc<World>, thread: &str, delegation: Delegation) -> Tools {
        tools(
            world.clone(),
            Origin {
                thread_id: Some(thread.into()),
                device_id: Some("dev-local".into()),
                delegation,
                ..Default::default()
            },
        )
    }

    fn last_created(world: &World) -> (Value, Value) {
        let writes = world.writes.lock().unwrap();
        let find = |wanted: &dyn Fn(&str, &Value) -> bool| {
            writes.iter().rev().find(|(m, p)| wanted(m, p)).map(|(_, p)| p.clone()).unwrap_or_default()
        };
        (
            find(&|m, p| m == methods::MUTATE && p["op"] == "createChat"),
            find(&|m, _| m == methods::QUEUE_COMMAND),
        )
    }

    #[tokio::test]
    async fn a_space_starts_threads_like_itself_each_in_its_own_worktree() {
        let world = space_world();
        let space = space_tools(&world, "space-thread", Delegation::Coordinator);
        let made = space.call("create_thread", json!({ "title": "Lexer", "prompt": "Write the lexer" })).await.unwrap();
        assert_eq!(made["kind"], "thread");
        assert_eq!(made["coordinatorId"], "space-thread");
        assert_eq!(made["status"], "running");
        let (row, run) = last_created(&world);
        assert_eq!(row["coordinatorId"], "space-thread");
        assert!(row.get("parentChatId").is_none() && row.get("childKind").is_none(), "{row}");
        assert_eq!(row["spaceId"], "space-1");
        assert_eq!(
            (&row["config"]["harness"], &row["config"]["model"], &row["config"]["reasoning"]),
            (&json!("claude-code"), &json!("opus"), &json!("high"))
        );
        assert_eq!(
            run["command"]["request"]["worktree"],
            json!({ "repoPath": "/repo/comet", "base": "HEAD", "spaceId": "space-1" })
        );
        assert!(methods_written(&world).contains(&methods::REGISTER_DELEGATED_TASK.to_owned()));

        space
            .call("create_thread", json!({ "title": "x", "prompt": "Look", "worktree": false, "model": "sonnet" }))
            .await
            .unwrap();
        let (row, run) = last_created(&world);
        assert_eq!((&row["cwd"], &row["config"]["model"]), (&json!("/repo/comet"), &json!("sonnet")));
        assert!(row["config"]["reasoning"].is_null(), "another model picks its own reasoning");
        assert!(run["command"]["request"].get("worktree").is_none_or(Value::is_null));

        space
            .call("create_thread", json!({ "title": "x", "prompt": "Go", "kind": "subagent", "base": "origin/main", "branch": "lexer" }))
            .await
            .unwrap();
        let (row, run) = last_created(&world);
        assert_eq!(row["coordinatorId"], "space-thread", "whatever it calls it, a space starts threads");
        assert_eq!(run["command"]["request"]["worktree"]["base"], "origin/main");
        assert_eq!(run["command"]["request"]["worktree"]["branch"], "lexer");

        space.call("create_thread", json!({ "title": "x", "prompt": "Go", "cloud": true })).await.unwrap();
        let (row, run) = last_created(&world);
        assert_eq!((&row["cloud"], &row["spaceId"], &row["coordinatorId"]), (&json!(true), &json!("space-1"), &json!("space-thread")));
        assert_eq!(row["config"]["model"], "opus");
        assert!(run["command"]["request"].get("worktree").is_none_or(Value::is_null));

        let blank = space.call("create_thread", json!({ "title": "x" })).await.unwrap_err();
        assert!(blank.contains("brief"), "{blank}");
        space.call("create_thread", json!({ "title": "x", "kind": "standalone" })).await.unwrap();
        assert!(last_created(&world).0.get("coordinatorId").is_none());

        let ordinary = parent_tools(&world, "stranger");
        assert!(ordinary.call("create_thread", json!({ "kind": "thread", "prompt": "x" })).await.is_err());
        let none = ordinary
            .call("create_thread", json!({ "kind": "standalone", "prompt": "x", "worktree": true }))
            .await
            .unwrap_err();
        assert!(none.contains("Git project"), "{none}");
    }

    #[tokio::test]
    async fn a_space_reaches_its_threads_and_a_thread_answers_by_finishing() {
        let world = space_world();
        let space = space_tools(&world, "space-thread", Delegation::Coordinator);
        let sent = space.call("send_message", json!({ "thread": "Parser", "text": "more" })).await.unwrap();
        assert_eq!(sent["taskId"], "task-thread-one");
        assert!(space.call("archive_thread", json!({ "thread": "Stranger" })).await.is_err());
        space.call("archive_thread", json!({ "thread": "Parser" })).await.unwrap();
        let listed = space.call("list_threads", json!({ "parent": "space-thread" })).await.unwrap();
        assert_eq!(listed["total"], 1);
        assert_eq!(listed["threads"][0]["coordinatorId"], "space-thread");
        let own = space.call("whoami", json!({})).await.unwrap();
        assert_eq!((&own["thread"]["role"], &own["thread"]["goal"]), (&json!("coordinator"), &json!("Ship it")));

        let thread = space_tools(&world, "thread-one", Delegation::SpaceThread);
        let refused = thread.call("send_message", json!({ "thread": "Importer", "text": "done" })).await.unwrap_err();
        assert!(refused.contains("final reply goes back"), "{refused}");
        let helper = thread.call("create_thread", json!({ "prompt": "help" })).await.unwrap();
        assert_eq!((&helper["kind"], &helper["parentThreadId"]), (&json!("subagent"), &json!("thread-one")));
    }

    #[tokio::test]
    async fn artifacts_belong_to_a_space_and_its_threads() {
        let world = space_world();
        let thread = space_tools(&world, "thread-one", Delegation::SpaceThread);
        let all = thread.call("read_artifact", json!({})).await.unwrap();
        let ids: Vec<&str> = all["artifacts"].as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["bbbb2222", "aaaa1111"], "newest first, and only this space's");
        thread.call("read_artifact", json!({ "artifact": "plan" })).await.unwrap();
        assert!(thread.call("read_artifact", json!({ "artifact": "cccc3333" })).await.is_err());
        thread.call("save_artifact", json!({ "title": "Notes", "text": "# Notes" })).await.unwrap();
        let writes = world.writes.lock().unwrap().clone();
        assert_eq!(writes[0].1, json!({ "chatId": "space-thread", "id": "aaaa1111", "targetDeviceId": "dev-local" }));
        assert_eq!(writes[1].0, methods::SAVE_ARTIFACT);
        assert_eq!(writes[1].1["chatId"], "thread-one");

        let ordinary = parent_tools(&world, "stranger");
        assert!(!ordinary.has("save_artifact") && !ordinary.has("read_artifact"));
        assert!(ordinary.call("save_artifact", json!({ "title": "x", "text": "x" })).await.is_err());
        let space = space_tools(&world, "space-thread", Delegation::Coordinator);
        let create = space.list().into_iter().find(|t| t.name == "create_thread").unwrap();
        assert_eq!(create.input_schema["properties"]["kind"]["enum"], json!(["thread", "standalone"]));
        assert!(create.input_schema["properties"].get("parent").is_none());
    }

    #[tokio::test]
    async fn only_a_space_speaks_through_tools() {
        let world = space_world();
        let space = space_tools(&world, "space-thread", Delegation::Coordinator);
        space.call("reply", json!({ "text": "It **shipped**." })).await.unwrap();
        space.call("react", json!({ "emoji": "🙌" })).await.unwrap();
        space.call("stay_silent", json!({ "reason": "still running" })).await.unwrap();
        space.call("stay_silent", json!({})).await.unwrap();
        let blank = space.call("reply", json!({ "text": " " })).await.unwrap_err();
        assert!(blank.contains("stay_silent"), "{blank}");
        let blank_react = space.call("react", json!({ "emoji": " " })).await.unwrap_err();
        assert!(blank_react.contains("emoji"), "{blank_react}");
        let writes = world.writes.lock().unwrap().clone();
        assert_eq!(
            writes,
            [
                (methods::REPLY.to_owned(), json!({ "chatId": "space-thread", "text": "It **shipped**." })),
                (
                    methods::REACT.to_owned(),
                    json!({ "chatId": "space-thread", "messageId": null, "emoji": "🙌", "remove": false }),
                ),
                (methods::STAY_SILENT.to_owned(), json!({ "chatId": "space-thread", "reason": "still running" })),
                (methods::STAY_SILENT.to_owned(), json!({ "chatId": "space-thread", "reason": null })),
            ]
        );
        for (thread, delegation) in [
            ("thread-one", Delegation::SpaceThread),
            ("stranger", Delegation::Parent),
            ("stranger", Delegation::Child),
            ("stranger", Delegation::Off),
        ] {
            let tools = space_tools(&world, thread, delegation);
            for (name, args) in [
                ("reply", json!({ "text": "x" })),
                ("react", json!({ "emoji": "👍" })),
                ("stay_silent", json!({})),
            ] {
                assert!(!tools.has(name), "{delegation:?} has {name}");
                assert!(tools.call(name, args).await.is_err());
            }
        }
        assert_eq!(world.writes.lock().unwrap().len(), 4);
    }

    #[tokio::test]
    async fn a_batch_says_which_thread_each_request_became() {
        let world = Arc::new(World::default());
        let tools = parent_tools(&world, "thread-alpha-1");
        let made = tools
            .call("create_threads", json!({ "requests": [{ "title": "A" }, { "title": "B", "model": "nope" }, { "title": "C" }] }))
            .await
            .unwrap();
        let mut noted: Vec<(u64, Value, Value)> = world
            .handed
            .lock()
            .unwrap()
            .iter()
            .map(|p| (p["index"].as_u64().unwrap(), p["title"].clone(), p["handedChatId"].clone()))
            .collect();
        noted.sort_by_key(|(index, ..)| *index);
        assert_eq!(noted.len(), 2, "the one refused became nothing");
        assert_eq!((noted[0].0, &noted[0].1), (0, &json!("A")));
        assert_eq!((noted[1].0, &noted[1].1), (2, &json!("C")));
        assert_eq!(noted[1].2, made["results"][2]["result"]["threadId"]);
    }

    #[tokio::test]
    async fn only_a_subagent_with_a_prompt_is_a_task_and_only_where_its_on() {
        let world = Arc::new(World::default());
        let tools = parent_tools(&world, "thread-alpha-1");
        for args in [
            json!({ "title": "no prompt" }),
            json!({ "kind": "side", "prompt": "thread with them" }),
            json!({ "kind": "standalone", "prompt": "on its own" }),
        ] {
            let made = tools.call("create_thread", args).await.unwrap();
            assert!(made.get("taskId").is_none(), "{made}");
        }
        let off = self::tools(
            world.clone(),
            Origin { thread_id: Some("thread-alpha-1".into()), ..Default::default() },
        );
        let made = off.call("create_thread", json!({ "prompt": "as before" })).await.unwrap();
        assert!(made.get("taskId").is_none());
        assert!(!methods_written(&world).contains(&methods::REGISTER_DELEGATED_TASK.to_owned()));
        assert!(!off.has("task_status") && !off.has("cancel_task"));
        let schema = |tools: &Tools| {
            tools.list().into_iter().find(|t| t.name == "create_thread").unwrap().input_schema["properties"].clone()
        };
        assert!(schema(&off).get("mode").is_none() && schema(&off).get("wait").is_some());
        assert!(schema(&tools).get("mode").is_some() && schema(&tools).get("wait").is_none());
    }

    #[tokio::test]
    async fn an_agent_works_with_its_own_children_unless_it_says_why_not() {
        let world = Arc::new(World {
            beta_parent: Some("thread-alpha-1".into()),
            extra_threads: vec![json!({
                "id": "thread-other-9", "deviceId": "dev-remote", "title": "Other", "archived": false,
                "spaceId": "space-remote", "createdAt": "2026-09-01T00:00:00Z",
                "config": { "harness": "codex", "model": null, "reasoning": null, "sandbox": "workspace-write" },
            })],
            ..Default::default()
        });
        let parent = parent_tools(&world, "thread-alpha-1");
        for (tool, args) in [
            ("send_message", json!({ "thread": "Other", "text": "hi" })),
            ("interrupt_thread", json!({ "thread": "Other" })),
            ("archive_thread", json!({ "thread": "Other" })),
        ] {
            let refused = parent.call(tool, args.clone()).await.unwrap_err();
            assert!(refused.contains("isn't your child"), "{tool}: {refused}");
            let mut peer = args;
            peer["peer"] = json!(true);
            parent.call(tool, peer).await.unwrap_or_else(|e| panic!("{tool}: {e}"));
        }
        assert!(
            !methods_written(&world).contains(&methods::REGISTER_DELEGATED_TASK.to_owned()),
            "another thread's turn wakes nobody here"
        );
        parent.call("get_thread", json!({ "thread": "Other" })).await.unwrap();
        parent.call("send_message", json!({ "thread": "Beta", "text": "more" })).await.unwrap();
        let child = tools(
            world.clone(),
            Origin {
                thread_id: Some("thread-beta-2".into()),
                delegation: Delegation::Child,
                ..Default::default()
            },
        );
        let told = child.call("send_message", json!({ "thread": "Alpha", "text": "done: 3" })).await.unwrap_err();
        assert!(told.contains("final reply goes back"), "{told}");
        child
            .call("send_message", json!({ "thread": "Alpha", "text": "stuck", "peer": true }))
            .await
            .unwrap();
        child.call("send_message", json!({ "thread": "Other", "text": "hi" })).await.unwrap_err();
    }

    #[tokio::test]
    async fn a_wait_that_gives_up_goes_on_in_the_background() {
        let world = Arc::new(World::default());
        let tools = parent_tools(&world, "thread-alpha-1");
        let made = tools
            .call("create_thread", json!({ "prompt": "slow", "mode": "wait", "timeout_secs": 1 }))
            .await
            .unwrap();
        assert_eq!(made["turn"]["outcome"], "timedOut");
        assert!(made["note"].as_str().unwrap().contains("woken"));
        let writes = world.writes.lock().unwrap().clone();
        let updated = writes.iter().find(|(m, _)| m == methods::UPDATE_DELEGATED_TASK).unwrap();
        assert_eq!(updated.1["action"], "async");
    }

    #[tokio::test]
    async fn tasks_are_listed_and_cancelled_by_id() {
        let world = Arc::new(World::default());
        let tools = parent_tools(&world, "thread-alpha-1");
        let listed = tools.call("task_status", json!({})).await.unwrap();
        assert_eq!(listed["tasks"][0]["taskId"], "t1");
        assert_eq!(listed["tasks"][0]["unreachable"], true);
        tools.call("task_status", json!({ "task": "nope" })).await.unwrap_err();
        let cancelled = tools.call("cancel_task", json!({ "task": "t1" })).await.unwrap();
        assert_eq!(cancelled["status"], "cancelled");
        tools.call("cancel_task", json!({ "task": "nope" })).await.unwrap_err();
    }

    #[tokio::test]
    async fn wait_on_an_idle_thread_returns_immediately() {
        let world = Arc::new(World::default());
        let tools = tools(world, Origin::default());
        let waited = tools
            .call(
                "wait_for_turn",
                json!({ "thread": "alpha", "timeout_secs": 5 }),
            )
            .await
            .unwrap();
        assert_eq!(waited["turn"]["outcome"], "completed");
        assert_eq!(waited["turn"]["replies"][0]["text"], "hello back");
    }

    #[tokio::test]
    async fn send_with_wait_keeps_waiting_until_a_turn_lands() {
        let world = Arc::new(World::default());
        let tools = tools(world, Origin::default());
        let started = std::time::Instant::now();
        let sent = tools
            .call(
                "send_message",
                json!({ "thread": "alpha", "text": "hi", "wait": true, "timeout_secs": 1 }),
            )
            .await
            .unwrap();
        assert_eq!(sent["turn"]["outcome"], "timedOut");
        assert!(started.elapsed() >= Duration::from_millis(900));
    }

    #[tokio::test]
    async fn batches_dispatch_all_threads_before_waiting_and_keep_partial_results() {
        for (name, requests) in [
            (
                "create_threads",
                json!([
                    {"prompt": "first", "wait": true, "timeout_secs": 1},
                    {"harness": "not-a-harness"},
                    {"prompt": "second", "wait": true, "timeout_secs": 1},
                ]),
            ),
            (
                "send_messages",
                json!([
                    {"thread": "alpha", "text": "first", "wait": true, "timeout_secs": 1},
                    {"thread": "missing", "text": "invalid"},
                    {"thread": "beta", "text": "second", "wait": true, "timeout_secs": 1},
                ]),
            ),
        ] {
            let world = Arc::new(World {
                dispatch_barrier: Some(tokio::sync::Barrier::new(2)),
                ..Default::default()
            });
            let tools = tools(world.clone(), Origin::default());
            let reply = tokio::time::timeout(
                Duration::from_secs(3),
                crate::jsonrpc::handle_request(
                    &tools,
                    json!(42),
                    "tools/call",
                    json!({"name": name, "arguments": {"requests": requests}}),
                ),
            )
            .await
            .expect("both dispatches must proceed while other requests are waiting");
            assert_eq!(reply["result"]["isError"], false, "{reply}");
            let results = &reply["result"]["structuredContent"]["results"];
            for i in [0, 2] {
                assert_eq!(results[i]["index"], i);
                assert_eq!(results[i]["isError"], false, "{reply}");
                assert_eq!(results[i]["result"]["turn"]["outcome"], "timedOut");
            }
            assert_eq!(results[1]["index"], 1);
            assert_eq!(results[1]["isError"], true);
            let writes = world.writes.lock().unwrap();
            let dispatched: Vec<_> = writes
                .iter()
                .filter(|(method, _)| method == methods::QUEUE_COMMAND)
                .collect();
            assert_eq!(dispatched.len(), 2);
            assert_ne!(dispatched[0].1["chatId"], dispatched[1].1["chatId"]);
        }
    }

    #[tokio::test]
    async fn invalid_batch_sizes_have_no_side_effects() {
        let world = Arc::new(World::default());
        let tools = tools(world.clone(), Origin::default());
        for name in ["create_threads", "send_messages"] {
            for requests in [vec![], vec![json!({"prompt": "hello"}); MAX_BATCH + 1]] {
                assert!(
                    tools
                        .call(name, json!({"requests": requests}))
                        .await
                        .is_err()
                );
            }
        }
        assert!(world.writes.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn wait_on_background_is_offered_only_where_the_runtime_wakes_its_agent() {
        let world = Arc::new(World::default());
        let offered = |thread: Option<&str>, waits: bool| {
            let tools = tools(
                world.clone(),
                Origin {
                    thread_id: thread.map(str::to_owned),
                    waits_on_background: waits,
                    ..Default::default()
                },
            );
            (tools.has("wait_on_background"), tools.waits_on_background())
        };
        assert_eq!(offered(Some("thread-alpha-1"), true), (true, true));
        assert_eq!(offered(Some("thread-alpha-1"), false), (false, false));
        assert_eq!(offered(None, true), (false, false));
        let codex = tools(
            world.clone(),
            Origin {
                thread_id: Some("thread-alpha-1".into()),
                ..Default::default()
            },
        );
        let call = crate::jsonrpc::handle_request(
            &codex,
            json!(1),
            "tools/call",
            json!({ "name": "wait_on_background", "arguments": { "task_ids": ["b1"] } }),
        )
        .await;
        assert!(call["error"]["message"].as_str().unwrap().contains("unknown tool"), "{call}");
    }

    fn origin(thread: &str) -> Origin {
        Origin {
            thread_id: Some(thread.into()),
            device_id: None,
            ..Default::default()
        }
    }

    fn tools_from(world: &Arc<World>, thread: &str) -> Tools {
        tools(world.clone(), origin(thread))
    }

    #[tokio::test]
    async fn a_thread_creates_threads_with_no_more_access_than_its_own() {
        let supervised = json!({
            "id": "thread-careful", "deviceId": "dev-local", "title": "Careful",
            "archived": false, "spaceId": "space-1",
            "config": { "harness": "claude-code", "sandbox": "workspace-write", "access": "supervised" },
            "createdAt": "2026-09-01T00:00:00Z"
        });
        let world = Arc::new(World {
            extra_threads: vec![supervised],
            ..Default::default()
        });
        let tools = tools_from(&world, "thread-careful");
        tools.call("create_thread", json!({})).await.unwrap();
        tools
            .call("create_thread", json!({"access": "supervised", "plan": true}))
            .await
            .unwrap();
        let capped = tools
            .call("create_thread", json!({"access": "full-access", "sandbox": "danger-full-access"}))
            .await
            .unwrap();
        assert!(capped["accessCapped"].as_str().unwrap().contains("no more"), "{capped}");
        let writes = world.writes.lock().unwrap();
        let created: Vec<&Value> = writes
            .iter()
            .filter(|(_, w)| w["op"] == "createChat")
            .map(|(_, w)| w)
            .collect();
        assert_eq!(created.len(), 3);
        assert_eq!(created[0]["config"]["access"], "supervised", "inherited");
        assert_eq!(created[1]["config"]["plan"], true);
        assert_eq!(created[2]["config"]["access"], "supervised", "capped");
        assert_eq!(created[2]["config"]["sandbox"], "workspace-write", "capped");
        drop(writes);
        tools_from(&world, "thread-alpha-1")
            .call("create_thread", json!({}))
            .await
            .unwrap();
        let writes = world.writes.lock().unwrap();
        let last = writes
            .iter()
            .rev()
            .find(|(_, w)| w["op"] == "createChat")
            .unwrap();
        assert!(last.1["config"].get("access").is_none());
    }

    #[tokio::test]
    async fn a_thread_created_without_a_model_runs_its_creators() {
        let world = Arc::new(World::default());
        let alpha = tools_from(&world, "thread-alpha-1");
        let created = alpha.call("create_thread", json!({})).await.unwrap();
        assert_eq!(created["model"], "opus", "inherited");
        let picked = alpha
            .call("create_thread", json!({"model": "sonnet"}))
            .await
            .unwrap();
        assert_eq!(picked["model"], "sonnet", "an explicit pick wins");
        let off_catalog = json!({
            "id": "thread-custom", "deviceId": "dev-local", "title": "Custom",
            "archived": false, "spaceId": "space-1",
            "config": { "harness": "claude-code", "model": "gateway/x", "sandbox": "workspace-write" },
            "createdAt": "2026-09-01T00:00:00Z"
        });
        let world = Arc::new(World {
            extra_threads: vec![off_catalog],
            ..Default::default()
        });
        let created = tools_from(&world, "thread-custom")
            .call("create_thread", json!({}))
            .await
            .unwrap();
        assert!(created["model"].is_null(), "{created}");
        let writes = world.writes.lock().unwrap();
        assert!(writes[0].1["config"]["model"].is_null());
    }

    #[tokio::test]
    async fn delegation_enforces_max_depth_and_vertical_sibling_rule() {
        let world = Arc::new(World {
            beta_parent: Some("thread-alpha-1".into()),
            deep: true,
            extra_threads: vec![json!({
                "id": "thread-sibling-2", "deviceId": "dev-local", "title": "Sibling",
                "parentChatId": "thread-alpha-1", "archived": false, "spaceId": "space-1",
                "createdAt": "2026-09-02T00:00:00Z"
            })],
            ..Default::default()
        });
        // depth 0 -> depth 1 allowed
        let created = tools(world.clone(), origin("thread-alpha-1"))
            .call("create_thread", json!({}))
            .await
            .unwrap();
        assert_eq!(created["parentThreadId"], "thread-alpha-1");
        assert_eq!(created["rootChatId"], "thread-alpha-1");
        assert_eq!(created["depth"], 1);

        // depth 1 -> depth 2 allowed
        let nested = tools(world.clone(), origin("thread-beta-2"))
            .call("create_thread", json!({}))
            .await
            .unwrap();
        assert_eq!(nested["parentThreadId"], "thread-beta-2");
        assert_eq!(nested["rootChatId"], "thread-alpha-1");
        assert_eq!(nested["depth"], 2);

        // depth 2 -> depth 3 allowed
        let nested3 = tools(world.clone(), origin("thread-gamma-3"))
            .call("create_thread", json!({}))
            .await
            .unwrap();
        assert_eq!(nested3["parentThreadId"], "thread-gamma-3");
        assert_eq!(nested3["rootChatId"], "thread-alpha-1");
        assert_eq!(nested3["depth"], 3);

        // depth 3 -> depth 4 refused (default max_depth = 3)
        for (from, args) in [
            ("thread-delta-4", json!({})),
            ("thread-delta-4", json!({"kind":"standalone"})),
            ("thread-delta-4", json!({"parent":"Alpha"})),
        ] {
            let refused = tools(world.clone(), origin(from))
                .call("create_thread", args)
                .await
                .unwrap_err();
            assert!(
                refused.contains("depth limit reached"),
                "{refused}"
            );
        }

        let root = tools(world.clone(), Origin::default());
        assert!(
            root.call("create_thread", json!({"parent":"Delta"}))
                .await
                .unwrap_err()
                .contains("exceeds max_depth")
        );
        let batch = root
            .call(
                "create_threads",
                json!({"requests":[{"parent":"Delta"}, {"parent":"Beta"}]}),
            )
            .await
            .unwrap();
        let results = batch["results"].as_array().unwrap();
        assert_eq!(results[0]["isError"], true);
        assert_ne!(results[1]["isError"], true);
        assert!(
            world
                .writes
                .lock()
                .unwrap()
                .iter()
                .all(|(_, w)| w["parentChatId"] != "thread-delta-4")
        );

        // Capy vertical-tree communication: sibling messaging blocked without peer: true
        let sib_sender = tools(
            world.clone(),
            Origin {
                thread_id: Some("thread-beta-2".into()),
                device_id: Some("dev-local".into()),
                delegation: Delegation::Child,
                ..Default::default()
            },
        );
        let sib_err = sib_sender
            .call("send_message", json!({ "thread": "Sibling", "text": "hey" }))
            .await
            .unwrap_err();
        assert!(sib_err.contains("Sibling messaging is disabled"), "{sib_err}");
        assert!(sib_err.contains("board_*"), "{sib_err}");
        sib_sender
            .call(
                "send_message",
                json!({ "thread": "Sibling", "text": "urgent handoff", "peer": true, "no_reply": true, "urgent": true, "delivery": "inject" }),
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_cloud_child_runs_on_its_own_machine_with_clouds_agents() {
        let world = Arc::new(World::default());
        let alpha = tools(world.clone(), origin("thread-alpha-1"));
        let created = alpha
            .call("create_thread", json!({"cloud": true}))
            .await
            .unwrap();
        assert_eq!(created["deviceId"], "cloud-child");
        assert_eq!(
            created["harness"], "claude-code",
            "Cloud's first agent by default"
        );
        let sent = world
            .writes
            .lock()
            .unwrap()
            .iter()
            .find(|(method, w)| method == methods::MUTATE && w["op"] == "createChat")
            .map(|(_, w)| w.clone())
            .unwrap();
        assert_eq!(sent["cloud"], true);
        assert_eq!(sent["parentChatId"], "thread-alpha-1");
        let refused = alpha
            .call("create_thread", json!({"cloud": true, "harness": "acp.gemini"}))
            .await
            .unwrap_err();
        assert!(refused.contains("built-in agents only"), "{refused}");
    }

    #[tokio::test]
    async fn connected_means_installed_enabled_and_not_known_signed_out() {
        let accounts = |active: bool| {
            json!({ "accounts": [{
                "id": "a1", "harness": "claude-code", "active": active,
                "email": null, "planLabel": null
            }], "warnings": [] })
        };
        let unknown = tools(Arc::new(World::default()), Origin::default());
        let listed = unknown.call("list_harnesses", json!({})).await.unwrap();
        let claude = &listed["harnesses"][0];
        assert_eq!(claude["signedIn"], Value::Null);
        assert_eq!(claude["connected"], true);
        assert_eq!(listed["harnesses"][1]["connected"], false);

        let signed_out = Arc::new(World {
            accounts: Some(accounts(false)),
            ..Default::default()
        });
        let tools_out = tools(signed_out.clone(), Origin::default());
        let listed = tools_out.call("list_harnesses", json!({})).await.unwrap();
        assert_eq!(listed["harnesses"][0]["signedIn"], false);
        assert_eq!(listed["harnesses"][0]["connected"], false);
        assert_eq!(listed["harnesses"][0]["available"], true);
        let created = tools_out
            .call("create_thread", json!({"harness": "claude-code"}))
            .await
            .unwrap();
        assert!(
            created["warning"]
                .as_str()
                .unwrap()
                .contains("not look signed in"),
            "{created}"
        );

        let signed_in = Arc::new(World {
            accounts: Some(accounts(true)),
            ..Default::default()
        });
        let tools_in = tools(signed_in, Origin::default());
        let listed = tools_in.call("list_harnesses", json!({})).await.unwrap();
        assert_eq!(listed["harnesses"][0]["signedIn"], true);
        assert_eq!(listed["harnesses"][0]["connected"], true);
        let created = tools_in.call("create_thread", json!({})).await.unwrap();
        assert!(created.get("warning").is_none());
    }

    #[tokio::test]
    async fn remote_login_state_and_nested_kinds_use_the_selected_host() {
        let world = Arc::new(World {
            beta_parent: Some("thread-alpha-1".into()),
            deep: true,
            accounts: Some(json!({"accounts": [], "warnings": []})),
            remote_accounts: Some(json!({"accounts": [{
                "id": "remote-account", "harness": "codex", "active": true,
                "email": null, "planLabel": null
            }], "warnings": []})),
            ..Default::default()
        });
        let top = tools(world.clone(), origin("thread-alpha-1"));
        let listed = top
            .call("list_harnesses", json!({"device":"Worker"}))
            .await
            .unwrap();
        assert_eq!(listed["harnesses"][0]["signedIn"], true);
        assert_eq!(listed["harnesses"][0]["connected"], true);
        assert_eq!(listed["harnesses"][1]["connected"], false);
        let created = top
            .call("create_thread", json!({"kind":"side", "device":"Worker"}))
            .await
            .unwrap();
        assert_eq!(created["kind"], "side");
        assert_eq!(created["parentThreadId"], "thread-alpha-1");
        assert_eq!(created["deviceId"], "dev-remote");
        assert_eq!(created["harness"], "codex");
        assert!(created.get("warning").is_none(), "{created}");
        // thread-beta-2 (depth 1) may spawn children on remote host within max_depth 3.
        let beta_batch = tools(world.clone(), origin("thread-beta-2"))
            .call(
                "create_threads",
                json!({"requests":[
                    {"kind":"side", "device":"Worker"},
                    {"kind":"standalone", "device":"Worker"},
                    {"parent":"Alpha", "device":"Worker"}
                ]}),
            )
            .await
            .unwrap();
        for result in beta_batch["results"].as_array().unwrap() {
            assert_eq!(result["isError"], false, "{result}");
        }
        // thread-delta-4 (depth 3) is at max_depth and refused.
        let delta_batch = tools(world.clone(), origin("thread-delta-4"))
            .call(
                "create_threads",
                json!({"requests":[
                    {"kind":"side", "device":"Worker"},
                    {"kind":"standalone", "device":"Worker"},
                    {"parent":"Alpha", "device":"Worker"}
                ]}),
            )
            .await
            .unwrap();
        for result in delta_batch["results"].as_array().unwrap() {
            assert_eq!(result["isError"], true);
            assert!(
                result["error"]
                    .as_str()
                    .unwrap()
                    .contains("depth limit reached"),
                "{result}"
            );
        }
        let reads = world.reads.lock().unwrap();
        assert!(
            reads
                .iter()
                .any(|(method, params)| method == methods::LIST_AGENT_ACCOUNTS
                    && params["targetDeviceId"] == "dev-remote")
        );
        assert!(
            reads
                .iter()
                .all(|(_, params)| params["targetDeviceId"] == "dev-remote")
        );
    }

    #[tokio::test]
    async fn kinds_default_children_to_subagents_and_reject_invalid_arguments_before_writing() {
        let world = Arc::new(World::default());
        let root = tools(world.clone(), Origin::default());
        for args in [
            json!({"kind":"side"}),
            json!({"kind":"subagent"}),
            json!({"kind":"unknown"}),
            json!({"kind":"standalone", "parent":"Alpha", "title":"must not write"}),
        ] {
            assert!(root.call("create_thread", args).await.is_err());
        }
        assert!(world.writes.lock().unwrap().is_empty());
        let from_thread = tools(
            world.clone(),
            Origin {
                thread_id: Some("thread-alpha-1".into()),
                device_id: None,
                ..Default::default()
            },
        );
        for (args, kind, parent) in [
            (json!({"kind":"standalone"}), "standalone", Value::Null),
            (json!({"kind":"standalone", "parent":"  "}), "standalone", Value::Null),
            (json!({"kind":"side"}), "side", json!("thread-alpha-1")),
            (json!({"kind":"subagent"}), "subagent", json!("thread-alpha-1")),
            (json!({}), "subagent", json!("thread-alpha-1")),
            (json!({"parent":"Beta"}), "subagent", json!("thread-beta-2")),
            (json!({"kind":"side", "parent":"Beta"}), "side", json!("thread-beta-2")),
        ] {
            let created = from_thread.call("create_thread", args).await.unwrap();
            assert_eq!(created["kind"], kind);
            assert_eq!(created["parentThreadId"], parent);
            let writes = world.writes.lock().unwrap();
            let row = &writes.last().unwrap().1;
            if kind == "standalone" {
                assert!(row.get("parentChatId").is_none());
                assert!(row.get("childKind").is_none());
            } else {
                assert_eq!(row["parentChatId"], parent);
                assert_eq!(row["childKind"], kind);
            }
        }
        assert_eq!(
            root.call("create_thread", json!({})).await.unwrap()["kind"],
            "standalone"
        );
        assert_eq!(
            root.call("create_thread", json!({"kind":"side", "parent":"Alpha"}))
                .await
                .unwrap()["kind"],
            "side"
        );
        assert_eq!(
            root.call("create_thread", json!({"parent":"Alpha"})).await.unwrap()["kind"],
            "subagent"
        );
    }

    #[tokio::test]
    async fn project_and_device_resolution_scopes_names_and_exact_paths() {
        let world = Arc::new(World::default());
        let tools = tools(world.clone(), Origin::default());
        for args in [
            json!({"project":"comet"}),
            json!({"project":"/repo/comet"}),
            json!({"project":"space-1", "device":"Worker"}),
            json!({"project":"missing", "device":"Worker"}),
            json!({"device":"missing"}),
        ] {
            let error = tools.call("create_thread", args).await.unwrap_err();
            assert!(world.writes.lock().unwrap().is_empty(), "{error}");
        }
        let error = tools
            .call("create_thread", json!({"project":"/repo/comet"}))
            .await
            .unwrap_err();
        for candidate in ["space-1", "space-remote", "dev-local", "dev-remote"] {
            assert!(error.contains(candidate), "{error}");
        }
        for project in ["comet", "/repo/comet", "space-remote"] {
            let created = tools
                .call("create_thread", json!({"project":project,"device":"Worker"}))
                .await
                .unwrap();
            assert_eq!(created["deviceId"], "dev-remote");
            assert_eq!(created["project"]["id"], "space-remote");
            assert_eq!(created["harness"], "codex");
        }
        let created = tools
            .call("create_thread", json!({"project":"unique"}))
            .await
            .unwrap();
        assert_eq!(created["deviceId"], "dev-remote");
        let created = tools
            .call("create_thread", json!({"device":"dev-remote"}))
            .await
            .unwrap();
        assert!(created["project"].is_null());
        assert_eq!(created["deviceId"], "dev-remote");
        let created = tools.call("create_thread", json!({})).await.unwrap();
        assert_eq!(created["deviceId"], "dev-local");
    }

    #[tokio::test]
    async fn discovery_and_creation_use_the_selected_hosts_catalogs() {
        let world = Arc::new(World::default());
        let tools = tools(world.clone(), Origin::default());
        assert_eq!(
            tools.call("list_projects", json!({})).await.unwrap()["projects"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        let projects = tools
            .call("list_projects", json!({"device":"Worker"}))
            .await
            .unwrap();
        assert_eq!(projects["projects"].as_array().unwrap().len(), 2);
        assert!(
            projects["projects"]
                .as_array()
                .unwrap()
                .iter()
                .all(|p| p["deviceId"] == "dev-remote")
        );
        assert_eq!(
            tools.call("list_harnesses", json!({})).await.unwrap()["harnesses"][0]["id"],
            "claude-code"
        );
        assert_eq!(
            tools
                .call("list_harnesses", json!({"device":"Worker"}))
                .await
                .unwrap()["harnesses"][0]["id"],
            "codex"
        );
        assert_eq!(
            tools
                .call("list_models", json!({"harness":"codex", "device":"Worker"}))
                .await
                .unwrap()["models"][0]["id"],
            "remote-model"
        );
        assert_eq!(
            tools
                .call("list_models", json!({"harness":"claude-code"}))
                .await
                .unwrap()["models"][0]["id"],
            "opus"
        );
        for args in [
            json!({"device":"Worker", "harness":"claude-code"}),
            json!({"device":"Worker", "harness":"cursor"}),
            json!({"device":"Laptop", "harness":"codex"}),
            json!({"device":"Laptop", "harness":"mock"}),
            json!({"device":"Worker", "harness":"codex", "model":"opus"}),
        ] {
            assert!(tools.call("create_thread", args).await.is_err());
            assert!(world.writes.lock().unwrap().is_empty());
        }
        let created = tools
            .call(
                "create_thread",
                json!({"device":"Worker", "harness":"codex", "model":"remote-model"}),
            )
            .await
            .unwrap();
        assert_eq!(created["harness"], "codex");
        assert_eq!(created["model"], "remote-model");
        for method in [methods::LIST_HARNESSES, methods::LIST_MODELS] {
            let broken = Arc::new(World {
                catalog_error: Some(method),
                ..Default::default()
            });
            let tools = self::tools(broken.clone(), Origin::default());
            let error = tools
                .call(
                    "create_thread",
                    json!({"device":"Worker", "model":"remote-model"}),
                )
                .await
                .unwrap_err();
            assert!(
                error.contains("dev-remote") && error.contains("catalog unavailable"),
                "{error}"
            );
            assert!(broken.writes.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn remote_send_selects_the_remote_default_harness() {
        let world = Arc::new(World {
            beta_remote: true,
            ..Default::default()
        });
        let tools = tools(world.clone(), Origin::default());
        tools
            .call("send_message", json!({"thread": "Beta", "text":"go"}))
            .await
            .unwrap();
        assert_eq!(
            world.reads.lock().unwrap().last().unwrap().1["targetDeviceId"],
            "dev-remote"
        );
        assert_eq!(
            world.writes.lock().unwrap().last().unwrap().1["command"]["request"]["harness"],
            "codex"
        );
    }

    #[tokio::test]
    async fn mixed_batch_preserves_order_and_errors_per_request() {
        let world = Arc::new(World::default());
        let tools = tools(
            world.clone(),
            Origin {
                thread_id: Some("thread-alpha-1".into()),
                device_id: None,
                ..Default::default()
            },
        );
        let result = tools
            .call(
                "create_threads",
                json!({"requests":[
                    {"kind":"standalone", "device":"Worker", "project":"comet"},
                    {"kind":"standalone", "parent":"Alpha"},
                    {"kind":"side", "project":"space-1"},
                    {"kind":"bogus"}
                ]}),
            )
            .await
            .unwrap();
        let results = &result["results"];
        assert_eq!(results[0]["result"]["kind"], "standalone");
        assert_eq!(results[0]["result"]["deviceId"], "dev-remote");
        assert_eq!(results[1]["isError"], true);
        assert_eq!(results[2]["result"]["kind"], "side");
        assert_eq!(results[2]["result"]["parentThreadId"], "thread-alpha-1");
        assert_eq!(results[3]["isError"], true);
        for i in 0..4 {
            assert_eq!(results[i]["index"], i);
        }
        assert_eq!(world.writes.lock().unwrap().len(), 2);
    }

    struct DelayedTurn {
        world: World,
        sent: Mutex<Option<(i64, Instant, String)>>,
        reply_delay: Duration,
        never_reply: bool,
        message_id: Mutex<Option<String>>,
        no_transcript: bool,
        host_skew_millis: i64,
    }

    #[async_trait]
    impl RpcService for DelayedTurn {
        async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
            match method {
                methods::WATCH_THREADS => {
                    let reply = self.world.handle(method, params).await?;
                    let RpcReply::Stream(mut rows) = reply else {
                        unreachable!()
                    };
                    let mut rows = rows.next().await.unwrap();
                    if let Some((_, _, thread)) = self.sent.lock().unwrap().as_ref()
                        && thread != "thread-beta-2"
                    {
                        rows.as_array_mut().unwrap().push(json!({
                            "id": thread, "deviceId":"dev-remote", "archived":false,
                            "createdAt":chrono::Utc::now(), "config":{"harness":"codex", "sandbox":"workspace-write"}
                        }));
                    }
                    Ok(stream(rows))
                }
                methods::QUEUE_COMMAND => {
                    *self.message_id.lock().unwrap() =
                        params["command"]["messageId"].as_str().map(str::to_owned);
                    let reply = self.world.handle(method, params.clone()).await?;
                    *self.sent.lock().unwrap() = Some((
                        now_millis(),
                        Instant::now(),
                        params["chatId"].as_str().unwrap().into(),
                    ));
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    Ok(reply)
                }
                methods::WATCH_SESSIONS => {
                    let sent = self.sent.lock().unwrap().clone();
                    let Some((_, _, thread)) = sent else {
                        return Ok(stream(json!([])));
                    };
                    Ok(RpcReply::Stream(
                        futures::stream::once(async { json!([]) })
                            .chain(futures::stream::once(async move {
                                tokio::time::sleep(Duration::from_millis(50)).await;
                                json!([{"chatId":thread, "deviceId":"dev-remote", "status":"idle",
                                "updatedAt":chrono::Utc::now(), "lastCompletedTurn":"new-turn"}])
                            }))
                            .boxed(),
                    ))
                }
                methods::WATCH_DOC_MESSAGES => {
                    let sent = self.sent.lock().unwrap().clone();
                    let mut messages = json!([]);
                    if params["chatId"] == "thread-beta-2" {
                        let created_at = sent.as_ref().map_or_else(now_millis, |(t, _, _)| *t);
                        messages.as_array_mut().unwrap().push(json!({
                            "id":"previous-reply", "role":"assistant", "createdAt":created_at,
                            "deviceId":"dev-remote", "status":"complete", "parts":[{"kind":"text", "id":"t", "text":"old reply"}]
                        }));
                    }
                    if let Some(message_id) = self.message_id.lock().unwrap().clone() {
                        messages.as_array_mut().unwrap().push(json!({
                            "id":message_id, "role":"user", "createdAt":0, "deviceId":"dev-local",
                            "parts":[{"kind":"text", "id":"t", "text":"go"}]
                        }));
                    }
                    if self.no_transcript {
                        return Ok(RpcReply::Stream(futures::stream::empty().boxed()));
                    }
                    if let Some((timestamp, started, _)) = sent
                        && started.elapsed() >= self.reply_delay
                        && !self.never_reply
                    {
                        messages.as_array_mut().unwrap().push(json!({
                            "id":"new-reply", "role":"assistant", "createdAt":timestamp + self.host_skew_millis,
                            "deviceId":"dev-remote", "status":"complete", "parts":[{"kind":"text", "id":"t", "text":"new reply"}]
                        }));
                    }
                    Ok(stream(json!({"reset":messages})))
                }
                _ => self.world.handle(method, params).await,
            }
        }
    }

    #[tokio::test]
    async fn a_send_to_a_sleeping_host_still_goes_out() {
        let world = Arc::new(World {
            beta_remote: true,
            remote_dark: true,
            ..Default::default()
        });
        let tools = tools(world.clone(), Origin::default());
        let result = tools
            .call("send_message", json!({"thread": "Beta", "text":"go"}))
            .await
            .unwrap();
        assert_eq!(result["sent"]["delivery"], "run");
        {
            let writes = world.writes.lock().unwrap();
            let (method, params) = writes.last().unwrap();
            assert_eq!(method, methods::QUEUE_COMMAND);
            assert!(params.get("targetDeviceId").is_none(), "a local doc write, which wakes the host");
        }
        let read = tools
            .call("read_thread", json!({"thread": "Beta"}))
            .await
            .unwrap();
        assert!(read["total"].as_u64().unwrap() > 0);
        let info = tools.call("get_thread", json!({"thread": "Beta"})).await.unwrap();
        assert!(info["messageCount"].as_u64().unwrap() > 0);
    }

    #[tokio::test]
    async fn wait_allows_a_missing_session_and_a_late_remote_transcript() {
        for create in [true, false] {
            let service = Arc::new(DelayedTurn {
                world: World {
                    beta_remote: true,
                    ..Default::default()
                },
                sent: Mutex::new(None),
                reply_delay: Duration::from_millis(450),
                never_reply: false,
                message_id: Mutex::new(None),
                no_transcript: false,
                host_skew_millis: 0,
            });
            let tools = Tools::new(Arc::new(Pacific::with_client(
                memory_client(service),
                Origin::default(),
            )));
            let (name, args) = if create {
                (
                    "create_thread",
                    json!({"kind":"standalone", "device":"Worker", "prompt":"go", "wait":true, "timeout_secs":2}),
                )
            } else {
                (
                    "send_message",
                    json!({"thread": "Beta", "text":"go", "wait":true, "timeout_secs":2}),
                )
            };
            let result = tools.call(name, args).await.unwrap();
            assert_eq!(result["turn"]["outcome"], "completed", "{result}");
            assert_eq!(
                result["turn"]["replies"].as_array().unwrap().len(),
                1,
                "{result}"
            );
            assert_eq!(result["turn"]["replies"][0]["text"], "new reply");
        }
    }

    #[tokio::test]
    async fn standalone_wait_after_nonblocking_send_keeps_the_send_baseline() {
        for create in [true, false] {
            let service = Arc::new(DelayedTurn {
                world: World {
                    beta_remote: true,
                    ..Default::default()
                },
                sent: Mutex::new(None),
                reply_delay: Duration::from_millis(450),
                never_reply: false,
                message_id: Mutex::new(None),
                no_transcript: false,
                host_skew_millis: 0,
            });
            let tools = Tools::new(Arc::new(Pacific::with_client(
                memory_client(service),
                Origin::default(),
            )));
            let sent = if create {
                tools
                    .call(
                        "create_thread",
                        json!({"kind":"standalone", "device":"Worker", "prompt":"go", "wait":false}),
                    )
                    .await
                    .unwrap()
            } else {
                tools
                    .call(
                        "send_message",
                        json!({"thread": "Beta", "text":"go", "wait":false}),
                    )
                    .await
                    .unwrap()
            };
            let result = tools
                .call(
                    "wait_for_turn",
                    json!({"chat":sent["threadId"], "timeout_secs":2}),
                )
                .await
                .unwrap();
            assert_eq!(result["turn"]["outcome"], "completed", "{result}");
            assert_eq!(result["turn"]["replies"].as_array().unwrap().len(), 1);
            assert_eq!(result["turn"]["replies"][0]["text"], "new reply");
        }
    }

    #[tokio::test]
    async fn an_unreadable_transcript_never_makes_a_send_fail() {
        let service = Arc::new(DelayedTurn {
            world: World {
                beta_remote: true,
                ..Default::default()
            },
            sent: Mutex::new(None),
            reply_delay: Duration::ZERO,
            never_reply: false,
            message_id: Mutex::new(None),
            no_transcript: true,
            host_skew_millis: 0,
        });
        let tools = Tools::new(Arc::new(Pacific::with_client(
            memory_client(service.clone()),
            Origin::default(),
        )));
        let sent = tools
            .call("send_message", json!({"thread": "Beta", "text":"go"}))
            .await
            .expect("delivery reads nothing");
        assert_eq!(sent["sent"]["delivery"], "run");
        assert!(service.sent.lock().unwrap().is_some());

        let waited = tools
            .call(
                "send_message",
                json!({"thread": "Beta", "text":"go", "wait":true, "timeout_secs":1}),
            )
            .await
            .expect("a wait that can't follow the turn doesn't undo the send");
        assert_eq!(waited["sent"]["delivery"], "run", "{waited}");
        assert!(
            waited["turn"]["transcriptError"]
                .as_str()
                .is_some_and(|e| e.contains("stream ended")),
            "{waited}"
        );
        assert_eq!(waited["turn"]["replies"], json!([]));

        let thread = tools
            .call("get_thread", json!({"thread": "Beta"}))
            .await
            .unwrap();
        assert!(thread["transcriptError"].is_string(), "{thread}");
        assert_eq!(thread["id"], "thread-beta-2");
    }

    #[tokio::test]
    async fn an_older_host_sending_everything_reads_the_same_as_a_window() {
        let world = Arc::new(World::default());
        let tools = tools(world, Origin::default());
        let read = tools
            .call("read_thread", json!({"thread": "Beta", "limit":1}))
            .await
            .unwrap();
        assert_eq!(read["total"], 2);
        assert_eq!(read["returned"], 1);
        assert_eq!(read["olderRemaining"], 1);
        assert_eq!(read["messages"][0]["id"], "a1");
    }

    #[tokio::test]
    async fn wait_returns_the_reply_from_a_host_whose_clock_is_behind() {
        for create in [true, false] {
            let service = Arc::new(DelayedTurn {
                world: World {
                    beta_remote: true,
                    ..Default::default()
                },
                sent: Mutex::new(None),
                reply_delay: Duration::from_millis(100),
                never_reply: false,
                message_id: Mutex::new(None),
                no_transcript: false,
                host_skew_millis: -30_000,
            });
            let tools = Tools::new(Arc::new(Pacific::with_client(
                memory_client(service),
                Origin::default(),
            )));
            let (name, args) = if create {
                (
                    "create_thread",
                    json!({"kind":"standalone", "device":"Worker", "prompt":"go", "wait":true, "timeout_secs":2}),
                )
            } else {
                (
                    "send_message",
                    json!({"thread": "Beta", "text":"go", "wait":true, "timeout_secs":2}),
                )
            };
            let result = tools.call(name, args).await.unwrap();
            assert_eq!(result["turn"]["outcome"], "completed", "{result}");
            let replies = result["turn"]["replies"].as_array().unwrap();
            assert!(replies.iter().any(|r| r["text"] == "new reply"), "{result}");
        }
    }

    #[tokio::test]
    async fn completed_session_without_new_transcript_times_out_without_old_reply() {
        let service = Arc::new(DelayedTurn {
            world: World {
                beta_remote: true,
                ..Default::default()
            },
            sent: Mutex::new(None),
            message_id: Mutex::new(None),
            no_transcript: false,
            reply_delay: Duration::ZERO,
            never_reply: true,
            host_skew_millis: 0,
        });
        let tools = Tools::new(Arc::new(Pacific::with_client(
            memory_client(service),
            Origin::default(),
        )));
        let result = tools
            .call(
                "send_message",
                json!({"thread": "Beta", "text":"go", "wait":true, "timeout_secs":1}),
            )
            .await
            .unwrap();
        assert_eq!(result["turn"]["outcome"], "timedOut");
        assert_eq!(result["turn"]["replies"], json!([]));
    }

    #[tokio::test]
    async fn remote_replies_do_not_require_synchronized_clocks() {
        for host_skew_millis in [-1_000, 1_000] {
            for wait in [true, false] {
                let service = Arc::new(DelayedTurn {
                    world: World {
                        beta_remote: true,
                        ..Default::default()
                    },
                    sent: Mutex::new(None),
                    reply_delay: Duration::from_millis(450),
                    never_reply: false,
                    message_id: Mutex::new(None),
                    no_transcript: false,
                    host_skew_millis,
                });
                let tools = Tools::new(Arc::new(Pacific::with_client(
                    memory_client(service),
                    Origin::default(),
                )));
                let sent = tools
                    .call(
                        "send_message",
                        json!({
                            "thread": "Beta", "text":"go", "wait":wait, "timeout_secs":2
                        }),
                    )
                    .await
                    .unwrap();
                let result = if wait {
                    sent
                } else {
                    tools
                        .call(
                            "wait_for_turn",
                            json!({
                                "chat":sent["threadId"], "timeout_secs":2
                            }),
                        )
                        .await
                        .unwrap()
                };
                assert_eq!(
                    result["turn"]["outcome"], "completed",
                    "offset={host_skew_millis}, wait={wait}: {result}"
                );
                assert_eq!(
                    result["turn"]["replies"].as_array().unwrap().len(),
                    1,
                    "{result}"
                );
                assert_eq!(result["turn"]["replies"][0]["id"], "new-reply");
            }
        }
    }

    #[tokio::test]
    async fn initialize_and_list_over_jsonrpc() {
        let world = Arc::new(World::default());
        let rule = "with `create_threads` (or `create_thread`).";
        for side_threads_only in [true, false] {
            let origin = Origin {
                side_threads_only,
                ..Default::default()
            };
            let init = crate::jsonrpc::handle_request(
                &tools(world.clone(), origin),
                json!(1),
                "initialize",
                json!({}),
            )
            .await;
            let instructions = init["result"]["instructions"].as_str().unwrap();
            assert_eq!(instructions.ends_with(rule), side_threads_only);
        }
        let tools = tools(world, Origin::default());
        let init = crate::jsonrpc::handle_request(
            &tools,
            json!(1),
            "initialize",
            json!({ "protocolVersion": "2025-03-26" }),
        )
        .await;
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "pacific");
        let list =
            crate::jsonrpc::handle_request(&tools, json!(2), "tools/list", Value::Null).await;
        assert!(list["result"]["tools"].as_array().unwrap().len() >= 10);
        let bad = crate::jsonrpc::handle_request(
            &tools,
            json!(3),
            "tools/call",
            json!({ "name": "nope" }),
        )
        .await;
        assert_eq!(bad["error"]["code"], -32602);
        let whoami = crate::jsonrpc::handle_request(
            &tools,
            json!(4),
            "tools/call",
            json!({ "name": "whoami" }),
        )
        .await;
        assert_eq!(whoami["result"]["isError"], false);
        assert_eq!(
            whoami["result"]["structuredContent"]["localDeviceId"],
            "dev-local"
        );
    }

    #[tokio::test]
    async fn pooled_mcp_meta_tools_and_dynamic_instructions() {
        use crate::pool::{
            ExternalMcpPool, PoolFuture, PooledCallResult, PooledServerInfo, PooledToolSchema,
            PooledToolSummary,
        };

        struct FakePool;

        impl ExternalMcpPool for FakePool {
            fn list_servers(&self) -> PoolFuture<Vec<PooledServerInfo>> {
                Box::pin(async {
                    vec![
                        PooledServerInfo {
                            id: "srv-slack".into(),
                            agent_name: "slack".into(),
                            name: "Slack".into(),
                            account: None,
                            status: "connected".into(),
                            transport: "http".into(),
                            ready: true,
                            tool_count: Some(2),
                            error: None,
                        },
                        PooledServerInfo {
                            id: "srv-linear".into(),
                            agent_name: "linear".into(),
                            name: "Linear".into(),
                            account: None,
                            status: "needsAuth".into(),
                            transport: "http".into(),
                            ready: false,
                            tool_count: None,
                            error: None,
                        },
                    ]
                })
            }

            fn ready_server_names(&self) -> Vec<String> {
                vec!["slack".into()]
            }

            fn list_tools(
                &self,
                _scope: &crate::pool::SessionScope,
                server: Option<String>,
                search: Option<String>,
                _refresh: bool,
            ) -> PoolFuture<Result<Vec<PooledToolSummary>, String>> {
                Box::pin(async move {
                    let all = vec![
                        PooledToolSummary {
                            server: "slack".into(),
                            name: "slack_send_message".into(),
                            description: "Send a message to a Slack channel".into(),
                        },
                        PooledToolSummary {
                            server: "slack".into(),
                            name: "slack_add_reaction".into(),
                            description: "Add an emoji reaction".into(),
                        },
                    ];
                    let needle = search.map(|s| s.to_ascii_lowercase());
                    Ok(all
                        .into_iter()
                        .filter(|t| server.as_deref().is_none_or(|s| t.server == s))
                        .filter(|t| {
                            needle.as_deref().is_none_or(|q| {
                                t.name.to_ascii_lowercase().contains(q)
                                    || t.description.to_ascii_lowercase().contains(q)
                            })
                        })
                        .collect())
                })
            }

            fn tool_schema(
                &self,
                _scope: &crate::pool::SessionScope,
                server: String,
                tool: String,
            ) -> PoolFuture<Result<PooledToolSchema, String>> {
                Box::pin(async move {
                    if server == "slack" && tool == "slack_send_message" {
                        Ok(PooledToolSchema {
                            server,
                            name: tool,
                            description: "Send a message to a Slack channel".into(),
                            input_schema: json!({
                                "type": "object",
                                "properties": {
                                    "channel": { "type": "string" },
                                    "text": { "type": "string" }
                                },
                                "required": ["channel", "text"]
                            }),
                        })
                    } else {
                        Err(format!("unknown tool {server}:{tool}"))
                    }
                })
            }

            fn call_tool(
                &self,
                _scope: &crate::pool::SessionScope,
                server: String,
                tool: String,
                arguments: Value,
            ) -> PoolFuture<Result<PooledCallResult, String>> {
                Box::pin(async move {
                    if server == "slack" && tool == "slack_send_message" {
                        if arguments.get("text").and_then(Value::as_str) == Some("boom") {
                            return Ok(PooledCallResult {
                                content: vec![json!({"type": "text", "text": "channel_not_found"})],
                                structured_content: None,
                                is_error: true,
                            });
                        }
                        Ok(PooledCallResult {
                            content: vec![json!({"type": "text", "text": "ok"})],
                            structured_content: Some(json!({"ts": "123.456", "echo": arguments})),
                            is_error: false,
                        })
                    } else {
                        Err(format!("unknown tool {server}:{tool}"))
                    }
                })
            }
        }

        let world = Arc::new(World::default());
        let plain = tools(world.clone(), Origin::default());
        let plain_list =
            crate::jsonrpc::handle_request(&plain, json!(1), "tools/list", Value::Null).await;
        let plain_names: Vec<&str> = plain_list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(!plain_names.contains(&"mcp_tools"));
        assert!(!plain_names.contains(&"mcp_call"));

        let client = memory_client(world);
        let pooled = Tools::with_pool(
            Arc::new(Pacific::with_client(client, Origin::default())),
            Some(Arc::new(FakePool)),
        );
        let pooled_list =
            crate::jsonrpc::handle_request(&pooled, json!(2), "tools/list", Value::Null).await;
        let pooled_bytes = serde_json::to_vec(&pooled_list["result"]["tools"]).unwrap().len();
        assert!(
            pooled_bytes < 48_000,
            "tools/list with pooled meta-tools must stay well under Antigravity's eager cap, got {pooled_bytes} bytes"
        );
        let pooled_names: Vec<&str> = pooled_list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(pooled_names.contains(&"mcp_tools"));
        assert!(pooled_names.contains(&"mcp_call"));

        let init = crate::jsonrpc::handle_request(&pooled, json!(1), "initialize", json!({})).await;
        let instructions = init["result"]["instructions"].as_str().unwrap();
        assert!(
            instructions.contains("slack"),
            "connected external server must be named in instructions: {instructions}"
        );
        assert!(
            instructions.contains("pacific mcp"),
            "CLI instructions must be included: {instructions}"
        );

        let listed = pooled
            .call("mcp_tools", json!({ "server": "slack", "search": "send" }))
            .await
            .unwrap();
        let found = listed["tools"].as_array().unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["name"], "slack_send_message");

        assert!(pooled.call("mcp_tools", json!({ "tool": "slack_send_message" })).await.is_err());
        let schema = pooled
            .call("mcp_tools", json!({ "server": "slack", "tool": "slack_send_message" }))
            .await
            .unwrap();
        assert_eq!(schema["inputSchema"]["required"], json!(["channel", "text"]));

        let ok = pooled
            .call(
                "mcp_call",
                json!({ "server": "slack", "tool": "slack_send_message", "arguments": { "channel": "C1", "text": "hi" } }),
            )
            .await
            .unwrap();
        assert_eq!(ok["structuredContent"]["ts"], "123.456");

        let err = pooled
            .call(
                "mcp_call",
                json!({ "server": "slack", "tool": "slack_send_message", "arguments": { "channel": "C1", "text": "boom" } }),
            )
            .await
            .unwrap_err();
        assert!(err.contains("channel_not_found"), "unexpected err: {err}");
    }

    #[test]
    fn move_chat_read_terminal_and_placement_schemas_are_exposed() {
        let defs = catalog();
        let create = defs.iter().find(|d| d.name == "create_thread").unwrap();
        assert_eq!(
            create.input_schema["properties"]["placement"]["enum"],
            json!(["shared", "fresh"])
        );
        let batch = defs.iter().find(|d| d.name == "create_threads").unwrap();
        assert_eq!(
            batch.input_schema["properties"]["requests"]["items"]["properties"]["placement"]["enum"],
            json!(["shared", "fresh"])
        );
        let move_thread = defs.iter().find(|d| d.name == "move_thread").unwrap();
        assert!(move_thread.input_schema["properties"].get("target").is_some());
        assert!(move_thread.input_schema["properties"].get("stop_active_turn").is_some());
        let read_term = defs.iter().find(|d| d.name == "read_terminal").unwrap();
        assert!(read_term.input_schema["properties"].get("terminal_id").is_some());
        assert!(read_term.input_schema["properties"].get("thread_id").is_some());
        assert!(read_term.input_schema["properties"].get("chat_id").is_none());
        assert_eq!(read_term.input_schema["properties"]["lines"]["maximum"], 500);
        let parsed_alias: ReadTerminalArgs =
            serde_json::from_value(json!({ "chat_id": "legacy-id" })).unwrap();
        assert_eq!(parsed_alias.thread_id.as_deref(), Some("legacy-id"));
    }

    #[test]
    fn create_chat_args_deserialize_placement() {
        let parsed: CreateThreadArgs =
            serde_json::from_value(json!({ "cloud": true, "placement": "shared" })).unwrap();
        assert!(parsed.cloud);
        assert_eq!(
            parsed.placement,
            Some(pacific_proto::CloudDelegatePlacement::Shared)
        );
        let fresh: CreateThreadArgs =
            serde_json::from_value(json!({ "cloud": true, "placement": "fresh" })).unwrap();
        assert_eq!(
            fresh.placement,
            Some(pacific_proto::CloudDelegatePlacement::Fresh)
        );
    }

    #[tokio::test]
    async fn meta_harness_tools_fallbacks_hygiene_and_new_params() {
        use std::io::Cursor;

        // Custom RPC mock that echoes meta-harness RPC calls and handles TREE_POLICY_GET.
        struct MetaWorld {
            base: World,
            recorded: Mutex<Vec<(String, Value)>>,
            allow_siblings: bool,
            max_depth: u8,
        }
        #[async_trait]
        impl RpcService for MetaWorld {
            async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
                match method {
                    methods::TREE_POLICY_GET => Ok(RpcReply::Value(json!({
                        "maxDepth": self.max_depth,
                        "allowSiblingMessaging": self.allow_siblings,
                    }))),
                    methods::CODEMODE_EXEC
                    | methods::START_DRAFT_THREADS
                    | methods::STOP_TREE_CASCADE
                    | methods::RECORD_PROGRESS_NOTE
                    | methods::INBOX_READ
                    | methods::INBOX_COUNT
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
                    | methods::TELEMETRY_SUMMARY => {
                        self.recorded.lock().unwrap().push((method.into(), params.clone()));
                        Ok(RpcReply::Value(json!({ "ok": true, "method": method, "params": params })))
                    }
                    _ => self.base.handle(method, params).await,
                }
            }
        }

        // 1. Graceful fallbacks on older engine without SEARCH_THREADS / DISCOVER_SPACES / READ_THREAD_VIEW.
        let fallback_world = Arc::new(World {
            beta_parent: Some("thread-alpha-1".into()),
            extra_threads: vec![json!({
                "id": "thread-draft-9", "deviceId": "dev-local", "title": "Draft Task",
                "parentChatId": "thread-alpha-1", "archived": false, "spaceId": "space-1",
                "draft": true, "labels": ["wave-3"], "cwd": "/repo/comet-wt",
                "createdAt": "2026-09-05T00:00:00Z"
            })],
            ..Default::default()
        });
        let fb = tools(fallback_world.clone(), origin("thread-alpha-1"));

        let spaces = fb
            .call("discover_spaces", json!({ "query": "comet", "include_worktrees": true }))
            .await
            .unwrap();
        let space_rows = spaces["spaces"].as_array().unwrap();
        assert!(!space_rows.is_empty(), "{spaces}");
        let local_space = space_rows.iter().find(|s| s["id"] == "space-1").unwrap();
        assert_eq!(local_space["worktrees"], json!(["/repo/comet-wt"]));

        let found = fb
            .call("find_threads", json!({ "q": "draft:true label:wave-3 Draft" }))
            .await
            .unwrap();
        assert_eq!(found["total"], 1, "{found}");
        assert_eq!(found["hits"][0]["chatId"], "thread-draft-9");

        // read_thread compact / slice / search / extract fallback modes.
        let compact = fb
            .call("read_thread", json!({ "thread": "alpha", "mode": "compact", "max_chars_per_message": 5 }))
            .await
            .unwrap();
        assert_eq!(compact["mode"], "compact");
        assert!(compact["messages"][1]["text"].as_str().unwrap().starts_with("hello"));

        let searched = fb
            .call("read_thread", json!({ "thread": "alpha", "mode": "search", "pattern": "back" }))
            .await
            .unwrap();
        assert_eq!(searched["returned"], 1);
        assert_eq!(searched["messages"][0]["id"], "a1");

        let extracted = fb
            .call("read_thread", json!({ "thread": "alpha", "mode": "extract", "question": "hello back" }))
            .await
            .unwrap();
        assert_eq!(extracted["mode"], "extract");
        assert!(extracted["returned"].as_u64().unwrap() >= 1);

        let sliced = fb
            .call("read_thread", json!({ "thread": "alpha", "mode": "slice", "start": 0, "limit": 1, "role_glob": "user*" }))
            .await
            .unwrap();
        assert_eq!(sliced["returned"], 1);
        assert_eq!(sliced["messages"][0]["id"], "u1");

        // 2. Self-correcting schema validation error.
        let bad = fb
            .call("create_thread", json!({ "isolaton": "worktree" }))
            .await
            .unwrap_err();
        assert!(bad.contains("did you mean 'isolation'"), "{bad}");
        assert!(bad.contains("Minimal valid example:"), "{bad}");

        // 3. New create_thread params: isolation, stacked_on, draft (does not start), labels.
        //    Removed no-op fork_context must be rejected by schema validation.
        let fork_err = fb
            .call("create_thread", json!({ "fork_context": true }))
            .await
            .unwrap_err();
        assert!(fork_err.contains("unknown_field"), "{fork_err}");

        let draft = fb
            .call(
                "create_thread",
                json!({
                    "isolation": "worktree",
                    "stacked_on": "feat/base",
                    "draft": true,
                    "labels": ["meta", "w3b"],
                    "prompt": "do not start yet"
                }),
            )
            .await
            .unwrap();
        assert_eq!(draft["draft"], true);
        assert_eq!(draft["status"], "draft");
        assert_eq!(draft["isolation"], "worktree");
        assert_eq!(draft["stackedOn"], "feat/base");
        assert_eq!(draft["labels"], json!(["meta", "w3b"]));
        assert!(draft.get("sent").is_none(), "draft must not start");
        {
            let writes = fallback_world.writes.lock().unwrap();
            let create_w = &writes.last().unwrap().1;
            assert_eq!(create_w["isolation"], "worktree");
            assert_eq!(create_w["stackedOn"], "feat/base");
            assert_eq!(create_w["draft"], true);
            assert!(create_w.get("forkContext").is_none());
            assert_eq!(create_w["labels"], json!(["meta", "w3b"]));
        }

        // 4. Doom-loop warning appended on 3rd consecutive identical call.
        assert!(fb.call("whoami", json!({})).await.unwrap().get("doomLoopWarning").is_none());
        assert!(fb.call("whoami", json!({})).await.unwrap().get("doomLoopWarning").is_none());
        let third = fb.call("whoami", json!({})).await.unwrap();
        assert_eq!(third["doomLoopWarning"]["consecutiveCount"], 3, "{third}");

        // 5. Disk-spill truncation when blobs_dir is configured.
        let spill_dir = tempfile::tempdir().unwrap();
        let big_world = Arc::new(World {
            extra_threads: (0..40)
                .map(|i| {
                    json!({
                        "id": format!("thread-big-{i}"), "deviceId": "dev-local",
                        "title": format!("Long Thread Title {i} {}", "x".repeat(80)),
                        "archived": false, "spaceId": "space-1",
                        "createdAt": "2026-09-01T00:00:00Z"
                    })
                })
                .collect(),
            ..Default::default()
        });
        let spilling = Tools::new(Arc::new(Pacific::with_client(
            memory_client(big_world),
            Origin::default(),
        )))
        .with_blobs_dir(spill_dir.path().to_path_buf());
        let spilled = spilling.call("list_threads", json!({ "limit": 50 })).await.unwrap();
        assert_eq!(spilled["truncated"], true, "{spilled}");
        let spill_path = spilled["spillPath"].as_str().unwrap();
        assert!(std::path::Path::new(spill_path).exists());

        // 6. show_image auto-downscales >2048px PNG.
        let img_dir = tempfile::tempdir().unwrap();
        let img_path = img_dir.path().join("wide.png");
        let buf = image::ImageBuffer::from_fn(2400, 1200, |x, y| {
            image::Rgba([(x % 256) as u8, (y % 256) as u8, 90, 255])
        });
        let mut encoded = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(buf)
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        std::fs::write(&img_path, encoded.into_inner()).unwrap();
        let shown = fb
            .call("show_image", json!({ "path": img_path.to_string_lossy() }))
            .await
            .unwrap();
        assert_eq!(shown["imageTransform"]["resized"], true, "{shown}");
        assert!(shown["imageTransform"]["width"].as_u64().unwrap() <= 2048);

        // 7. All meta-harness RPC-backed tools + pacific_exec + dynamic TREE_POLICY_GET.
        let meta_world = Arc::new(MetaWorld {
            base: World { beta_parent: Some("thread-alpha-1".into()), deep: true, ..Default::default() },
            recorded: Mutex::new(Vec::new()),
            allow_siblings: true,
            max_depth: 2,
        });
        let mt = Tools::new(Arc::new(Pacific::with_client(
            memory_client(meta_world.clone()),
            origin("thread-alpha-1"),
        )));

        // Custom max_depth=2 enforced via TREE_POLICY_GET.
        assert!(tools_from_arc(meta_world.clone(), "thread-gamma-3")
            .call("create_thread", json!({}))
            .await
            .unwrap_err()
            .contains("depth limit reached (2 / max_depth 2)"));

        let sdk = mt.call("pacific_exec", json!({ "sdk_types": true })).await.unwrap();
        assert!(sdk["sdkTypes"].as_str().unwrap().contains("declare const pacific:"));

        for (tool, args) in [
            ("pacific_exec", json!({ "code": "return 42;", "run_id": "r1", "resume_from_run_id": "r0", "timeout_secs": 15 })),
            ("start_draft_threads", json!({ "chat_ids": ["c1"] })),
            ("stop_tree", json!({ "chat": "c1", "reason": "done" })),
            ("progress_note", json!({ "message": "50%" })),
            ("inbox_read", json!({ "limit": 10 })),
            ("inbox_count", json!({})),
            ("artifact_read", json!({ "path": "a.md" })),
            ("artifact_write", json!({ "path": "a.md", "content": "hi" })),
            ("artifact_patch", json!({ "path": "a.md", "target": "hi", "replacement": "yo" })),
            ("artifact_list", json!({ "prefix": "" })),
            ("artifact_copy", json!({ "from": "a.md", "to": "b.md" })),
            ("artifact_export", json!({ "path": "a.md", "destination": "/tmp/a.md" })),
            ("board_post", json!({ "topic": "t", "body": "b" })),
            ("board_read", json!({ "topic": "t" })),
            ("board_claim", json!({ "key": "k" })),
            ("board_release", json!({ "key": "k" })),
            ("board_vote", json!({ "proposal_id": "p", "choice": "yes" })),
            ("board_tally", json!({ "proposal_id": "p" })),
            ("verify_thread", json!({ "chat": "c1" })),
            ("memory_upsert", json!({ "path": "m.md", "content": "fact" })),
            ("memory_delete", json!({ "id": "m1" })),
            ("memory_list", json!({})),
            ("memory_search", json!({ "query": "fact" })),
            ("memory_snapshot", json!({})),
            ("refine_record", json!({ "trigger": "err", "evidence": "e", "outcome": "ok" })),
            ("refine_rollback", json!({ "id": "ref1" })),
            ("coordinator_goal", json!({ "action": "get" })),
            ("event_wake_policy", json!({ "action": "get" })),
            ("telemetry_summary", json!({})),
        ] {
            let res = mt.call(tool, args).await.unwrap_or_else(|e| panic!("{tool}: {e}"));
            assert_eq!(res["ok"], true, "{tool}: {res}");
        }
        assert_eq!(meta_world.recorded.lock().unwrap().len(), 29);

        // Verify exact param contracts fixed in R2B.
        {
            let rec = meta_world.recorded.lock().unwrap();
            let find = |m: &str| rec.iter().find(|(name, _)| name == m).map(|(_, p)| p);

            let mem_upsert = find(methods::MEMORY_UPSERT).unwrap();
            assert_eq!(mem_upsert["scope"], "thread");
            assert_eq!(mem_upsert["scopeId"], "thread-alpha-1");

            let export = find(methods::ARTIFACT_EXPORT).unwrap();
            assert_eq!(export["destination"], "/tmp/a.md");
            assert!(export.get("workspaceRoot").is_none());
            assert!(export.get("destRelPath").is_none());

            let goal = find(methods::COORDINATOR_GOAL).unwrap();
            assert_eq!(goal["chatId"], "thread-alpha-1");
            assert!(goal.get("coordinatorChatId").is_none());
        }

        // discover_spaces({}) must omit hasActiveThreads and includeWorktrees when unset.
        struct DiscoverCaptureWorld {
            base: World,
            recorded: Mutex<Vec<(String, Value)>>,
        }
        #[async_trait]
        impl RpcService for DiscoverCaptureWorld {
            async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
                if method == methods::DISCOVER_SPACES {
                    self.recorded.lock().unwrap().push((method.into(), params));
                    return Ok(RpcReply::Value(json!({ "spaces": [] })));
                }
                self.base.handle(method, params).await
            }
        }
        let disc_world = Arc::new(DiscoverCaptureWorld {
            base: World::default(),
            recorded: Mutex::new(Vec::new()),
        });
        let disc_tools = Tools::new(Arc::new(Pacific::with_client(
            memory_client(disc_world.clone()),
            origin("thread-alpha-1"),
        )));
        disc_tools.call("discover_spaces", json!({})).await.unwrap();
        {
            let rec = disc_world.recorded.lock().unwrap();
            assert_eq!(rec.len(), 1);
            assert!(rec[0].1.get("hasActiveThreads").is_none(), "{:?}", rec[0].1);
            assert!(rec[0].1.get("includeWorktrees").is_none(), "{:?}", rec[0].1);
        }

        // 8. Wrap MetaWorld in pacific_rpc::agent_service to verify ALL calling-thread tools pass AgentGuard.
        let guarded_world = Arc::new(MetaWorld {
            base: World { beta_parent: Some("thread-alpha-1".into()), deep: true, ..Default::default() },
            recorded: Mutex::new(Vec::new()),
            allow_siblings: true,
            max_depth: 3,
        });
        let guarded_svc = pacific_rpc::agent_service(guarded_world.clone(), "thread-alpha-1".to_owned());
        let guarded_tools = Tools::new(Arc::new(Pacific::with_client(
            memory_client(guarded_svc),
            origin("thread-alpha-1"),
        )));

        for (tool, args) in [
            ("pacific_exec", json!({ "code": "return 42;", "run_id": "r1" })),
            ("start_draft_threads", json!({ "chat_ids": ["c1"] })),
            ("stop_tree", json!({ "chat": "thread-beta-2", "reason": "done" })),
            ("progress_note", json!({ "message": "50%" })),
            ("inbox_read", json!({ "limit": 10 })),
            ("inbox_count", json!({})),
            ("artifact_read", json!({ "path": "a.md" })),
            ("artifact_write", json!({ "path": "a.md", "content": "hi" })),
            ("artifact_patch", json!({ "path": "a.md", "target": "hi", "replacement": "yo" })),
            ("artifact_list", json!({ "prefix": "" })),
            ("artifact_copy", json!({ "from": "a.md", "to": "b.md" })),
            ("artifact_export", json!({ "path": "a.md", "destination": "out/a.md" })),
            ("board_post", json!({ "topic": "t", "body": "b" })),
            ("board_read", json!({ "topic": "t" })),
            ("board_claim", json!({ "key": "k" })),
            ("board_release", json!({ "key": "k" })),
            ("board_vote", json!({ "proposal_id": "p", "choice": "yes" })),
            ("board_tally", json!({ "proposal_id": "p" })),
            ("verify_thread", json!({ "chat": "Beta" })),
            ("refine_record", json!({ "trigger": "err", "evidence": "e", "outcome": "ok", "changes": ["adjusted prompt"] })),
            ("coordinator_goal", json!({ "action": "get" })),
            ("event_wake_policy", json!({ "action": "set_thread", "thread_id": "Beta", "rules": [] })),
        ] {
            let res = guarded_tools
                .call(tool, args)
                .await
                .unwrap_or_else(|e| panic!("AgentGuard rejected {tool}: {e}"));
            assert_eq!(res["ok"], true, "{tool}: {res}");
        }
        {
            let rec = guarded_world.recorded.lock().unwrap();
            let find = |m: &str| rec.iter().find(|(name, _)| name == m).map(|(_, p)| p);

            let stop = find(methods::STOP_TREE_CASCADE).unwrap();
            assert_eq!(stop["chatId"], "thread-alpha-1");
            assert_eq!(stop["targetChatId"], "thread-beta-2");

            let verify = find(methods::VERIFY_THREAD).unwrap();
            assert_eq!(verify["chatId"], "thread-alpha-1");
            assert_eq!(verify["targetChatId"], "thread-beta-2");

            let refine = find(methods::REFINE_RECORD).unwrap();
            assert_eq!(refine["chatId"], "thread-alpha-1");
            assert_eq!(refine["changes"], json!(["adjusted prompt"]));
            assert!(refine.get("ops").is_none());

            let wake = find(methods::EVENT_WAKE_POLICY).unwrap();
            assert_eq!(wake["chatId"], "thread-alpha-1");
            assert_eq!(wake["threadId"], "thread-beta-2");

            let goal = find(methods::COORDINATOR_GOAL).unwrap();
            assert_eq!(goal["chatId"], "thread-alpha-1");
            assert!(goal.get("coordinatorChatId").is_none());

            let drafts = find(methods::START_DRAFT_THREADS).unwrap();
            assert_eq!(drafts["chatId"], "thread-alpha-1");
            assert_eq!(drafts["chatIds"], json!(["c1"]));
        }

        // 9. Direct mcp_call routes through post_process_raw_output (spill + doom-loop).
        let mcp_spill_dir = tempfile::tempdir().unwrap();
        let pooled_for_direct = Tools::with_pool(
            Arc::new(Pacific::with_client(memory_client(fallback_world.clone()), origin("thread-alpha-1"))),
            Some(Arc::new(FakeHugePool)),
        )
        .with_blobs_dir(mcp_spill_dir.path().to_path_buf());
        for i in 1..=3 {
            let outcome = pooled_for_direct
                .call_mcp_with_source(
                    "mcp_call",
                    json!({ "server": "slack", "tool": "dump", "arguments": { "q": "same" } }),
                    false,
                    None,
                )
                .await
                .unwrap();
            match outcome {
                ToolOutcome::Raw(res) => {
                    let text = res.content[0]["text"].as_str().unwrap();
                    assert!(text.contains("truncated"), "call {i} must spill large output");
                    if i == 3 {
                        assert!(
                            res.content.iter().any(|c| c["text"].as_str().is_some_and(|t| t.contains("Doom-loop guard"))),
                            "3rd identical direct mcp_call must include doom-loop warning: {:?}",
                            res.content
                        );
                    }
                }
                ToolOutcome::Value(v) => panic!("expected Raw outcome, got {v}"),
            }
        }

        struct FakeHugePool;
        impl crate::pool::ExternalMcpPool for FakeHugePool {
            fn ready_server_names(&self) -> Vec<String> {
                Vec::new()
            }
            fn list_servers(&self) -> crate::pool::PoolFuture<Vec<crate::pool::PooledServerInfo>> {
                Box::pin(async { Vec::new() })
            }
            fn list_tools(
                &self,
                _scope: &crate::pool::SessionScope,
                _server: Option<String>,
                _search: Option<String>,
                _refresh: bool,
            ) -> crate::pool::PoolFuture<Result<Vec<crate::pool::PooledToolSummary>, String>> {
                Box::pin(async { Ok(Vec::new()) })
            }
            fn tool_schema(
                &self,
                _scope: &crate::pool::SessionScope,
                _server: String,
                _tool: String,
            ) -> crate::pool::PoolFuture<Result<crate::pool::PooledToolSchema, String>> {
                Box::pin(async { Err("unused".into()) })
            }
            fn call_tool(
                &self,
                _scope: &crate::pool::SessionScope,
                _server: String,
                _tool: String,
                _args: Value,
            ) -> crate::pool::PoolFuture<Result<crate::pool::PooledCallResult, String>> {
                Box::pin(async {
                    Ok(crate::pool::PooledCallResult {
                        content: vec![json!({ "type": "text", "text": "y".repeat(20_000) })],
                        structured_content: None,
                        is_error: false,
                    })
                })
            }
        }

        fn tools_from_arc(w: Arc<MetaWorld>, chat: &str) -> Tools {
            Tools::new(Arc::new(Pacific::with_client(memory_client(w), origin(chat))))
        }
    }
}
