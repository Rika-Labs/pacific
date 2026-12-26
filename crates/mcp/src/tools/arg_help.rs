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

/// The most tools a search returns: past the first few they share a word and nothing else.
pub(crate) const MAX_SEARCH_RESULTS: usize = 8;

/// `names` that are not everyday tools, grouped by the word before their first underscore when
/// several share it.
pub(crate) fn grouped<'a>(names: impl Iterator<Item = &'a str>) -> Vec<(String, Vec<&'a str>)> {
    let names: Vec<&str> = names
        .filter(|n| !EVERYDAY.contains(n))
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
    ("read_thread", "query", "question"),
    ("read_thread", "chat", "thread"),
    ("get_thread", "chat", "thread"),
    ("stop_tree", "chat", "thread"),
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

        ("stop_tree", "thread") => "Thread to stop, with everything it started. Defaults to yours.",
        ("stop_tree", "reason") => "Why, for the record.",

        ("create_plugin", "description") => "What the plugin does, in a sentence.",
        ("create_plugin", "permissions") => "What it may do, from the list above. The person is asked to allow them.",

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
        assert!(checked >= 8, "{checked}");
    }

    #[test]
    fn other_names_for_an_argument_are_taken_and_never_overwrite_it() {
        assert_eq!(canonical("find_threads", json!({ "q": "a" })), json!({ "query": "a" }));
        assert_eq!(canonical("get_thread", json!({ "chat": "t" })), json!({ "thread": "t" }));
        let both = json!({ "q": "a", "query": "b" });
        assert_eq!(canonical("find_threads", both.clone()), both);
    }

    #[test]
    fn the_rest_of_the_tools_are_grouped_by_their_first_word() {
        let groups = grouped(["whoami", "mcp_tools", "mcp_call", "stop_tree", "list_themes"].into_iter());
        assert_eq!(groups, [
            ("mcp".to_owned(), vec!["mcp_tools", "mcp_call"]),
            ("other".to_owned(), vec!["stop_tree", "list_themes"]),
        ]);
    }
}
