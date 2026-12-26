use anyhow::{Context as _, ensure};
use pacific_rpc::methods;
use serde_json::{Value, json};

use super::{ToolDef, Tools};

const ACTIONS: &[(&str, &str)] = &[
    ("list_drive_files", "list"),
    ("read_drive_file", "read"),
    ("write_drive_file", "write"),
    ("search_drive", "search"),
    ("move_drive_file", "move"),
    ("delete_drive_file", "delete"),
    ("create_drive_folder", "mkdir"),
];

pub(super) fn action(name: &str) -> Option<&'static str> {
    ACTIONS
        .iter()
        .find(|(tool, _)| *tool == name)
        .map(|(_, action)| *action)
}

pub(super) fn add(tools: &mut Vec<ToolDef>) {
    let path = json!({"type":"string","description":"Relative to private Drive. No leading slash or '..'."});
    let rev = json!({"type":["string","integer"],"description":"Revision returned by Drive. A stale revision fails with HTTP 409."});
    for &(name, action) in ACTIONS {
        let (description, properties, required): (_, _, &[&str]) = match action {
            "list" => (
                "List immediate children in private Drive. Omit path for the root.",
                json!({"path":path}),
                &[],
            ),
            "read" => (
                "Read a Drive file by path or stable id. Returns text or base64 and the current rev.",
                json!({
                    "path":path, "id":{"type":"string","description":"Stable file ID from a Drive entry or link."}
                }),
                &[],
            ),
            "write" => (
                "Write a Drive file, creating missing folders. Give path or just name for the thread's default folder. Pass text or base64 within the 8 MiB JSON request limit. Omit rev on creation and supply the current rev to overwrite.",
                json!({
                    "path":path, "name":{"type":"string","description":"A filename in the default folder, instead of path."},
                    "text":{"type":"string","description":"Entire UTF-8 file."},
                    "base64":{"type":"string","description":"Entire binary file encoded as base64."},
                    "mime":{"type":"string","description":"File media type."},
                    "requestId":{"type":"string","description":"Reuse for a retry of the same write."},
                    "rev":rev
                }),
                &[],
            ),
            "search" => (
                "Search private Drive, optionally within a folder.",
                json!({
                    "query":{"type":"string","description":"Search terms."}, "path":path
                }),
                &["query"],
            ),
            "move" => (
                "Move or rename a Drive file or folder.",
                json!({"path":path,"to":path,"rev":rev}),
                &["path", "to"],
            ),
            "delete" => (
                "Delete a Drive file or folder. Supply its rev to guard against changes.",
                json!({"path":path,"rev":rev}),
                &["path"],
            ),
            "mkdir" => (
                "Create a folder in private Drive.",
                json!({"path":path}),
                &["path"],
            ),
            _ => unreachable!(),
        };
        tools.push(ToolDef {
            name,
            description,
            input_schema: json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}),
        });
    }
}

impl Tools {
    pub(super) async fn drive(&self, name: &str, mut body: Value) -> anyhow::Result<Value> {
        let action = action(name).context("unknown Drive tool")?;
        if body.is_null() {
            body = json!({});
        }
        let exactly_one = |a: &str, b: &str| body.get(a).is_some() != body.get(b).is_some();
        match action {
            "read" => ensure!(exactly_one("id", "path"), "provide either id or path"),
            "write" => {
                ensure!(
                    exactly_one("text", "base64"),
                    "provide either text or base64"
                );
                ensure!(exactly_one("name", "path"), "provide either name or path");
                if body.get("requestId").is_none() {
                    body["requestId"] = json!(uuid::Uuid::new_v4().to_string());
                }
            }
            "list" if body.get("path").is_none() => body["path"] = json!(""),
            _ => {}
        }
        let mut result = self
            .pacific
            .call(
                methods::DRIVE_CALL,
                json!({
                    "chatId": self.pacific.origin().thread_id, "action": action, "body": body,
                }),
            )
            .await?;
        if matches!(action, "write" | "read" | "move")
            && result["dir"] != true
            && let Some(id) = result["id"].as_str()
        {
            result["url"] = json!(format!("pacific://open/drive/{id}"));
        }
        Ok(result)
    }
}
