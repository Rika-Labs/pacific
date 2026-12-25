//! The names Pacific's parts had before it was Pacific. Threads saved then still say them, so what
//! reads a thread takes both; nothing writes them.

/// The Cloud agent choice saved as this before it was `pacificMcpOnly`.
pub const MCP_ONLY_FIELD: &str = "zeronMcpOnly";

/// What a preview's channel is called on the wire. Cloud machines from before the rename take no
/// other name, so it stays.
pub const PREVIEW_CHANNEL: &str = "zeron-preview-v1";

/// The usage report Claude gateways answer with, which are not ours to rename.
pub fn is_usage_schema(name: &str) -> bool {
    matches!(name, "pacific.claude-usage.v1" | "zeron.claude-usage.v1")
}

/// Whether a branch is one this app made for a worktree.
pub fn is_own_branch(name: &str) -> bool {
    name.starts_with("pacific/") || name.starts_with("zeron/")
}

/// Whether an MCP server in a transcript is this app's own.
pub fn is_own_server(name: &str) -> bool {
    matches!(name, "pacific" | "zeron")
}

/// Our MCP tool that calls another.
pub fn is_call_tool(name: &str) -> bool {
    matches!(name, "pacific_call" | "zeron_call")
}

/// `mcp__pacific__whoami` and its like: the tool's own name.
pub fn own_tool(name: &str) -> Option<&str> {
    ["pacific", "zeron"].iter().find_map(|app| {
        let rest = name.strip_prefix("mcp__").and_then(|n| n.strip_prefix(app)?.strip_prefix("__"));
        rest.or_else(|| {
            let rest = name.strip_prefix(app)?;
            rest.strip_prefix("__").or_else(|| rest.strip_prefix(['.', '/']))
        })
    })
}

/// The command a shell line runs, ours by either name.
pub fn is_own_command(name: &str) -> bool {
    let name = name.strip_suffix(".exe").or_else(|| name.strip_suffix(".cmd")).unwrap_or(name);
    matches!(name, "pacific" | "pacific-engine" | "zeron" | "zeron-engine")
}

/// A mentioned file's path, from its link.
pub fn mentioned_file(link: &str) -> Option<&str> {
    link.strip_prefix(crate::file_mentions::FILE_MENTION_SCHEME).or_else(|| link.strip_prefix("zeron-file:"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_saved_under_the_old_name_still_read() {
        for name in ["mcp__zeron__whoami", "zeron__whoami", "zeron.whoami", "zeron/whoami", "mcp__pacific__whoami", "pacific/whoami"] {
            assert_eq!(own_tool(name), Some("whoami"), "{name}");
        }
        assert_eq!(own_tool("mcp__github__whoami"), None);
        assert_eq!(own_tool("zeronish"), None);
        assert!(is_own_server("zeron") && is_own_command("zeron.exe") && !is_own_command("zero"));
        let old = crate::file_mentions::file_mention_links("See [a.rs](zeron-file:src/a.rs)");
        assert_eq!(old.iter().map(|l| l.path.as_str()).collect::<Vec<_>>(), ["src/a.rs"]);
        let call = crate::ToolCall::Mcp {
            server: "zeron".into(),
            tool: "zeron_call".into(),
            input: Some(serde_json::json!({ "tool": "show_image", "arguments": { "path": "/a.png" } })),
        };
        let (server, tool, _) = crate::delegation::unwrap_compact_bridge(&call).unwrap();
        assert_eq!((server.as_str(), tool.as_str()), ("pacific", "show_image"));
    }
}
