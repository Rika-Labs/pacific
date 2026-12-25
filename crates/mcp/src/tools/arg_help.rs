//! What agents read about a tool's arguments: a line on every parameter, an example for the
//! tools used most, and the other names an argument is accepted under.

use serde_json::{Value, json};

use super::ToolDef;

/// The tools most work needs. A plain listing shows these in full and only names the rest.
pub(crate) const EVERYDAY: &[&str] = &[
    "whoami",
    "find_threads",
    "read_thread",
    "get_thread",
    "create_thread",
    "create_threads",
    "send_message",
    "task_status",
    "wait_on_background",
    "run_command",
    "list_devices",
    "list_harnesses",
    "list_models",
    "show_visual",
    "show_image",
    "reply",
    "react",
    "stay_silent",
];

/// Groups no agent used in 188 live trials. They work, and a search or `--all` shows them, but a plain
/// listing leaves them out.
const RARE: &[&str] = &[
    "board_", "artifact_", "memory_", "refine_", "inbox_", "progress_note", "verify_thread", "start_draft_threads",
    "coordinator_goal", "event_wake_policy", "telemetry_summary",
];

/// The most tools a search returns: past the first few they share a word and nothing else.
pub(crate) const MAX_SEARCH_RESULTS: usize = 8;

/// `names` that are neither everyday nor rare tools, grouped by the word before their first underscore when
/// several share it.
pub(crate) fn grouped<'a>(names: impl Iterator<Item = &'a str>) -> Vec<(String, Vec<&'a str>)> {
    let names: Vec<&str> = names
        .filter(|n| !EVERYDAY.contains(n) && !RARE.iter().any(|rare| n.starts_with(rare)))
        .collect();
    let prefix = |n: &str| n.split('_').next().unwrap_or(n).to_owned();
    let mut groups: Vec<(String, Vec<&str>)> = Vec::new();
    let mut other = Vec::new();
    for name in &names {
        let key = prefix(name);
        if matches!(key.as_str(), "list" | "create" | "read" | "get")
            || names.iter().filter(|n| prefix(n) == key).count() < 2
        {
            other.push(*name);
        } else if let Some((_, group)) = groups.iter_mut().find(|(k, _)| *k == key) {
            group.push(name);
        } else {
            groups.push((key, vec![name]));
        }
    }
    if !other.is_empty() {
        groups.push(("other".to_owned(), other));
    }
    groups
}

/// (tool, or "" for the ones below, another name for the argument, its name)
const ALIASES: &[(&str, &str, &str)] = &[
    ("find_threads", "q", "query"),
    ("find_threads", "search", "query"),
    ("discover_spaces", "q", "query"),
    ("memory_search", "q", "query"),
    ("read_thread", "query", "question"),
    ("read_thread", "chat", "thread"),
    ("get_thread", "chat", "thread"),
    ("stop_tree", "chat", "thread"),
    ("verify_thread", "chat", "thread"),
    ("verify_thread", "acceptance_spec", "spec"),
    ("start_draft_threads", "chat_ids", "thread_ids"),
    ("board_post", "message", "body"),
    ("board_release", "mark_completed", "completed"),
    ("artifact_write", "text", "content"),
    ("memory_upsert", "key", "path"),
    ("refine_rollback", "refinement_id", "id"),
    ("event_wake_policy", "chat_id", "thread_id"),
];

/// Gives arguments sent under another name their own, unless both were sent.
pub(super) fn canonical(tool: &str, mut args: Value) -> Value {
    if let Some(obj) = args.as_object_mut() {
        for (_, alias, name) in ALIASES.iter().filter(|(t, ..)| *t == tool) {
            if !obj.contains_key(*name)
                && let Some(value) = obj.remove(*alias)
            {
                obj.insert((*name).to_owned(), value);
            }
        }
    }
    args
}

/// Adds what the schemas in the catalogs leave out.
pub(super) fn describe(tools: &mut [ToolDef]) {
    for tool in tools {
        if let Some(example) = example(tool.name) {
            tool.input_schema["examples"] = json!([example]);
        }
        let Some(props) = tool.input_schema.get_mut("properties").and_then(Value::as_object_mut) else {
            continue;
        };
        for (param, schema) in props {
            if schema.get("description").is_none()
                && let Some(help) = help(tool.name, param)
                && let Some(schema) = schema.as_object_mut()
            {
                schema.insert("description".into(), json!(help));
            }
        }
    }
}

fn example(tool: &str) -> Option<Value> {
    Some(match tool {
        "find_threads" => json!({ "query": "refresh token status:completed after:7d" }),
        "read_thread" => json!({ "thread": "3f2a91c0", "question": "Which port did they settle on?" }),
        "get_thread" => json!({ "thread": "3f2a91c0" }),
        "create_thread" => json!({ "title": "Fix login test", "prompt": "In crates/auth, login_expires fails about 1 run in 5. Find out why, fix it, and run the test 20 times. Reply with the cause and the result." }),
        "create_threads" => json!({ "requests": [
            { "title": "Audit API", "prompt": "…the whole task…", "wake": "all" },
            { "title": "Audit UI", "prompt": "…the whole task…", "wake": "all" }
        ] }),
        "send_message" => json!({ "thread": "3f2a91c0", "text": "Also cover the empty-list case." }),
        "run_command" => json!({ "command": "cargo test -p auth", "timeout_secs": 300 }),
        "wait_on_background" => json!({ "task_ids": ["b1f2"] }),
        "board_claim" => json!({ "key": "auth-module", "write_scopes": ["crates/auth/**"], "ttl_secs": 1800 }),
        "artifact_write" => json!({ "path": "plans/api.md", "content": "# API plan\n…" }),
        "verify_thread" => json!({ "thread": "3f2a91c0", "spec": "login_expires passes 20 times in a row", "checks": ["cargo test -p auth login_expires"] }),
        "pacific_exec" => json!({ "code": "const { hits } = await pacific.find_threads({ query: 'refresh token', limit: 5 }); return await Promise.all(hits.map(h => pacific.read_thread({ thread: h.threadId, question: 'What was the cause?' })));" }),
        _ => return None,
    })
}

fn help(tool: &str, param: &str) -> Option<&'static str> {
    Some(match (tool, param) {
        ("find_threads", "query") => {
            "Words from the thread, in any order, and/or filters: status:working|input|completed|failed, project:, device:, harness:, file:src/auth.rs, label:, branch:, parent:<thread id>, tree:<root id>, after:7d, before:2026-01-31. \"Quotes\" match exactly. Omit it for the newest threads."
        }
        ("find_threads", "include_archived") => "Also search archived threads.",
        ("find_threads", "limit") => "Most threads to return (default 25).",

        ("read_thread", "question") => {
            "What you want to know. Returns only the messages about it, oldest first (mode extract). Best first choice for a long thread."
        }
        ("read_thread", "pattern") => "Regular expression. Returns the matching messages with the ones around them (mode search).",
        ("read_thread", "mode") => {
            "Rarely needed: `question` implies extract, `pattern` search, `start` or `role_glob` slice. compact: the newest messages, shortened."
        }
        ("read_thread", "start") => "Index of the first message to return, 0 being the oldest (mode slice).",
        ("read_thread", "limit") => "Most messages to return.",
        ("read_thread", "offset") => "Newest messages to skip, to page back through the thread.",
        ("read_thread", "role_glob") => "Only messages by this role: user, assistant or system.",
        ("read_thread", "max_chars_per_message") => "Shorten each message to this many characters.",
        ("read_thread", "include_reasoning") => "Include the agent's reasoning.",
        ("read_thread", "include_tools") => "Include a line for each tool call.",

        ("create_thread", "kind") => {
            "subagent: a child that reports back to you. side: a side conversation for the person. standalone: a session with no parent."
        }
        ("create_thread", "prompt") => "The whole task. The new thread can't see this conversation, so include paths, constraints and what to reply with.",
        ("create_thread", "title") => "A short name for the work, as the person will see it.",
        ("create_thread", "project") => "Project id or name to work in. Defaults to yours.",
        ("create_thread", "device") => "Device id or exact name to run on. Defaults to this one.",
        ("create_thread", "parent") => "Parent thread. Defaults to yours.",
        ("create_thread", "harness") => "Agent to run (see list_harnesses). Defaults to yours.",
        ("create_thread", "model") => "Model id (see list_models). Defaults to yours.",
        ("create_thread", "reasoning") => "Reasoning effort, where the model has one.",
        ("create_thread", "sandbox") => "What its commands may touch. Never more than yours.",
        ("create_thread", "access") => "Leave out to give it what you have. With anything lower it stops at a command or edit until the person approves, and may wait for hours.",
        ("create_thread", "plan") => "Start in plan mode: it proposes, and changes nothing.",
        ("create_thread", "branch") => "Name for the new worktree's branch.",
        ("create_thread", "base") => "Branch or commit the new worktree starts from.",
        ("create_thread", "cwd") => "Folder to work in, instead of a project.",
        ("create_thread", "cloud") => "Run on a Cloud machine of its own.",
        ("create_thread", "placement") => "For Cloud: shared uses your machine, fresh starts a new one.",
        ("create_thread", "isolation") => "worktree: its own checkout and branch; use it when several threads change the same project at once. shared: your folder. cloud: its own machine.",
        ("create_thread", "worktree") => "Give it its own Git worktree on a new branch.",
        ("create_thread", "stacked_on") => "Thread or branch whose work this one builds on.",
        ("create_thread", "draft") => "Create it without starting it; start it with start_draft_threads.",
        ("create_thread", "labels") => "Labels to find it by later (find_threads label:).",
        ("create_thread" | "send_message", "wait") => "Block until the turn ends. Only for something short you can't go on without.",
        (_, "timeout_secs") => "Most seconds to wait.",

        ("send_message", "text") => "The message.",
        ("send_message", "mode") => "async (default) returns at once and the result wakes you; wait blocks for the reply; queue holds it until the current turn ends; steer reaches a running turn; run starts one.",
        ("send_message", "delivery") => "steer: into the running turn. followup: after it. inject: add to the thread without starting a turn.",
        ("send_message", "no_reply") => "Hand it over without waiting for or being woken by an answer.",
        ("send_message", "urgent") => "Deliver now, even if other messages are being batched.",

        ("respond_to_input", "answers") => "One entry per question: its id and the chosen labels, or free text.",
        ("archive_thread", "archived") => "false restores it.",
        ("move_thread", "target") => "Device id or name to move it to, or \"cloud\".",
        ("move_thread", "stop_active_turn") => "Stop a running turn first. Without it, a working thread isn't moved.",
        ("read_terminal", "terminal_id") => "Terminal to read. Omit for the thread's open one.",
        ("read_terminal", "thread_id") => "Thread the terminal belongs to. Defaults to yours.",
        ("read_terminal", "lines") => "Lines to return, counted from the end.",
        ("list_models", "harness") => "Harness id, from list_harnesses.",
        ("create_threads", "requests") => "One entry per thread, each with create_thread's arguments.",
        ("send_messages", "requests") => "One entry per message, each with send_message's arguments.",

        ("discover_spaces", "query") => "Words from a project's name, path or description. Omit for all.",
        ("discover_spaces", "device") => "Only projects on this device.",
        ("discover_spaces", "include_worktrees") => "List Git worktrees too (default true).",
        ("discover_spaces", "has_active_threads") => "true: only projects where a thread is working now.",

        ("start_draft_threads", "thread_ids") => "Ids of the drafts to start.",
        ("stop_tree", "thread") => "Thread to stop, with everything it started. Defaults to yours.",
        ("stop_tree", "reason") => "Why, for the record.",
        ("progress_note", "message") => "One line on where the work stands. Your parent can see it; it doesn't wake them.",
        ("inbox_read", "class") => "Only items of this kind, as inbox_count names them.",
        ("inbox_read", "sender") => "Only items from this sender.",

        ("artifact_export", "path") => "The artifact's path.",
        ("artifact_export", "destination") => "File to write, relative to the workspace.",
        ("artifact_export", "dest_rel_path") => "Same as destination.",
        ("artifact_export", "workspace_root") => "Workspace folder. Defaults to yours.",
        ("artifact_list", "prefix") => "Only paths that start with this.",
        ("artifact_read", "offset") => "First line to return, from 0.",
        ("artifact_read", "limit") => "Most lines to return.",
        ("artifact_read" | "artifact_write" | "artifact_patch", "path") => "Path in the shared Drive, like plans/api.md. Not a file on disk.",
        ("artifact_write", "content") => "The whole new content.",
        ("artifact_write", "content_type") => "MIME type. Defaults to text.",
        ("artifact_patch", "target") => "Exact text to replace. It has to occur once.",
        ("artifact_patch", "replacement") => "Text to put there.",
        ("artifact_copy", "from") => "Path to copy.",
        ("artifact_copy", "to") => "Path for the copy.",
        (_, "expected_revision") => "The revision you read. The write fails if someone changed it since.",

        ("board_post" | "board_read", "topic") => "Topic name, agreed with the other threads.",
        ("board_post", "body") => "The post. It wakes nobody.",
        ("board_post", "key") => "Posting again with the same key replaces the earlier post.",
        ("board_post", "metadata") => "Extra JSON to keep with it.",
        ("board_read", "since_seq") => "Only posts after this number (the last read's nextSeq).",
        ("board_claim", "key") => "Name of what you're claiming. Others who claim it are refused until you release it.",
        ("board_claim", "write_scopes") => "Paths or globs you're about to change.",
        ("board_claim", "blocked_by") => "Claims that have to be released first.",
        ("board_claim", "ttl_secs") => "Seconds until the claim lapses on its own.",
        ("board_claim", "note") => "What you're doing with it.",
        ("board_release", "key") => "The claim to release.",
        ("board_release", "completed") => "true marks the work as done, which unblocks claims waiting on it.",
        ("board_vote" | "board_tally", "proposal_id") => "The proposal's id.",
        ("board_vote", "choice") => "Your choice.",
        ("board_vote", "rationale") => "Why.",
        ("board_tally", "quorum") => "Votes needed for a result.",

        ("verify_thread", "thread") => "Thread whose work to check.",
        ("verify_thread", "spec") => "What has to be true for the work to pass.",
        ("verify_thread", "checks") => "Commands that have to succeed.",
        ("verify_thread", "repo_diff") => "The diff to review. Defaults to the thread's own changes.",
        ("verify_thread", "changed_files") => "Files the work changed.",
        ("verify_thread", "harness") => "Agent that does the checking. Defaults to one from another vendor.",
        ("verify_thread", "model") => "Model that does the checking.",
        ("verify_thread", "cwd") => "Folder to run the checks in. Defaults to the thread's.",
        ("verify_thread", "blind") => "Hide the thread's own claims from the checker.",

        ("memory_search", "query") => "Words to look for.",
        ("memory_upsert", "path") => "Name of the entry, like testing/flaky.md. Writing to it again replaces it.",
        ("memory_upsert", "content") => "The whole entry.",
        ("memory_upsert", "title") => "A short title.",
        ("memory_upsert", "metadata") => "Extra JSON to keep with it.",
        ("memory_delete", "id") => "The entry's id. Or give its path.",
        ("memory_delete", "path") => "The entry's path, when you don't have its id.",
        ("memory_snapshot", "max_chars") => "Shorten the snapshot to this many characters.",
        ("memory_snapshot", "project_id") => "Project whose memory to include.",
        ("memory_upsert" | "memory_list" | "memory_search", "kind") => "prompt, memory, skill or subagent.",
        (_, "scope") => "Who sees it: global, space, project or thread.",

        ("create_plugin", "description") => "What the plugin does, in a sentence.",
        ("create_plugin", "permissions") => "What it may do, from the list above. The person is asked to allow them.",

        ("refine_record", "trigger") => "What prompted the change.",
        ("refine_record", "evidence") => "What showed it was needed.",
        ("refine_record", "outcome") => "What happened after.",
        ("refine_record", "ops") => "The edits, as JSON operations.",
        ("refine_record", "changes") => "The edits, in words.",
        ("refine_rollback", "id") => "The refinement to undo.",
        ("refine_rollback", "reason") => "Why.",

        ("coordinator_goal", "action") => "What to do with the goal.",
        ("coordinator_goal", "id" | "goal_id") => "The goal's id.",
        ("coordinator_goal", "title") => "Short name of the goal.",
        ("coordinator_goal", "kind") => "The goal's type and its settings, as JSON.",
        ("coordinator_goal", "coordinator_chat_id") => "Thread that runs the goal. Defaults to yours.",
        ("coordinator_goal", "swarm_shape") => "How the work is split between threads.",
        ("coordinator_goal", "budget_usd") => "Most to spend, in US dollars.",
        ("coordinator_goal", "max_concurrent") => "Most threads working at once.",
        ("coordinator_goal", "allowed_models") => "Models its threads may use.",
        ("coordinator_goal", "approved") => "For decide: whether it's approved.",
        ("coordinator_goal", "value") => "For observe: the measured value.",
        ("coordinator_goal", "note") => "For observe or decide: a remark.",
        ("coordinator_goal", "summary") => "For complete: what was achieved.",
        ("coordinator_goal", "docs") => "For set_docs: the documents, as JSON.",
        ("coordinator_goal", "doc_kind") => "Which document to set or read.",
        ("coordinator_goal", "content") => "That document's text.",

        ("event_wake_policy", "action") => "Read the rules, set them for a space or thread, or evaluate one event against them.",
        ("event_wake_policy", "thread_id") => "Thread the rules are for. Defaults to yours.",
        ("event_wake_policy", "event") => "The event, for set or evaluate.",
        ("event_wake_policy", "rule_action") => "What the event does.",
        ("event_wake_policy", "rules") => "All the rules at once, as JSON.",

        ("telemetry_summary", "run_id") => "One run. Omit for the whole tree.",
        ("telemetry_summary", "since_secs") => "Only the last this many seconds.",
        ("telemetry_summary", "include_events") => "Return each event too.",

        ("pacific_exec", "code") => "JavaScript, run as an async function body: `return` what you want back. `pacific.<tool name>({...})` calls a tool.",
        ("pacific_exec", "run_id") => "Names this run, so a later one can resume it.",
        ("pacific_exec", "resume_from_run_id") => "Reuse the finished workflow steps of this run.",
        ("pacific_exec", "sdk_types") => "Return the SDK's TypeScript declarations instead of running code.",

        (_, "scope_id") => "Whose copy. Defaults to your thread tree or project.",
        (_, "root_chat_id") => "Root thread of the tree. Defaults to yours.",
        (_, "space_id") => "The space's id. Defaults to yours.",
        (_, "limit") => "Most to return.",
        (_, "action") => "What to do.",
        (_, "wake") => "When the result wakes you: each, any (first), all (batch settled), or tree (entire subtree settled).",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_parameter_is_described() {
        let mut tools = super::super::catalog();
        super::super::delegation::adapt(&mut tools, crate::Delegation::Parent);
        describe(&mut tools);
        let bare: Vec<String> = tools
            .iter()
            .flat_map(|tool| {
                let props = tool.input_schema.get("properties").and_then(Value::as_object).into_iter().flatten();
                props
                    .filter(|(_, schema)| schema.get("description").is_none())
                    .map(|(param, _)| format!("{}.{param}", tool.name))
            })
            .collect();
        assert!(bare.is_empty(), "no description: {bare:?}");
    }

    #[test]
    fn examples_pass_their_own_schema() {
        let mut tools = super::super::catalog();
        super::super::delegation::adapt(&mut tools, crate::Delegation::Parent);
        describe(&mut tools);
        let mut checked = 0;
        for tool in &tools {
            for example in tool.input_schema.get("examples").and_then(Value::as_array).into_iter().flatten() {
                checked += 1;
                if let Err(report) = crate::hygiene::validate_args_with_hints(tool.name, &tool.input_schema, example) {
                    panic!("{}", report.formatted);
                }
            }
        }
        assert!(checked >= 10, "{checked}");
    }

    #[test]
    fn other_names_for_an_argument_are_taken_and_never_overwrite_it() {
        assert_eq!(canonical("find_threads", json!({ "q": "a" })), json!({ "query": "a" }));
        assert_eq!(canonical("verify_thread", json!({ "chat": "t" })), json!({ "thread": "t" }));
        let both = json!({ "q": "a", "query": "b" });
        assert_eq!(canonical("find_threads", both.clone()), both);
    }

    #[test]
    fn the_rest_of_the_tools_are_grouped_by_their_first_word() {
        let groups = grouped(["whoami", "mcp_tools", "mcp_call", "board_post", "stop_tree", "list_themes"].into_iter());
        assert_eq!(groups, [
            ("mcp".to_owned(), vec!["mcp_tools", "mcp_call"]),
            ("other".to_owned(), vec!["stop_tree", "list_themes"]),
        ]);
    }
}
