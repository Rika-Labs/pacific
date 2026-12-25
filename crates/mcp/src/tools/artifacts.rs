use anyhow::Context as _;
use pacific_proto::Thread;
use pacific_rpc::methods;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{ToolDef, Tools};
use crate::pacific::Delegation;

pub(super) const SAVE_ARTIFACT: &str = "save_artifact";
pub(super) const READ_ARTIFACT: &str = "read_artifact";

#[derive(Deserialize)]
pub(super) struct SaveArtifactArgs {
    #[serde(default)]
    id: Option<String>,
    title: String,
    #[serde(alias = "content", alias = "markdown")]
    text: String,
}

#[derive(Deserialize, Default)]
pub(super) struct ReadArtifactArgs {
    #[serde(default, alias = "id")]
    artifact: Option<String>,
}

pub(super) fn add(tools: &mut Vec<ToolDef>, delegation: Delegation) {
    if !delegation.in_a_space() {
        return;
    }
    tools.push(ToolDef {
        name: SAVE_ARTIFACT,
        description: "Keep a Markdown document with the space: a plan, decisions, findings, a report. The person opens it from the space's panel, and the space and its threads can read it. Saving with an existing id replaces that one.",
        input_schema: json!({ "type": "object", "properties": {
            "title": { "type": "string", "description": "A short name, as the person will see it." },
            "text": { "type": "string", "description": "The whole document, in Markdown." },
            "id": { "type": "string", "description": "One of your own artifacts to replace. Omit for a new one." }
        }, "required": ["title", "text"] }),
    });
    tools.push(ToolDef {
        name: READ_ARTIFACT,
        description: "Read a document the space or one of its threads saved. Omit artifact to list them all, newest first.",
        input_schema: json!({ "type": "object", "properties": {
            "artifact": { "type": "string", "description": "The artifact's id, or its exact title." }
        } }),
    });
}

impl Tools {
    pub(super) async fn save_artifact(&self, args: SaveArtifactArgs) -> anyhow::Result<Value> {
        let saved = self
            .pacific
            .call(
                methods::SAVE_ARTIFACT,
                json!({
                    "chatId": self.pacific.origin().thread_id,
                    "id": args.id,
                    "title": args.title,
                    "text": args.text,
                }),
            )
            .await?;
        Ok(json!({ "artifact": saved, "message": "Saved. The person can open it from the space's panel." }))
    }

    pub(super) async fn read_artifact(&self, args: ReadArtifactArgs) -> anyhow::Result<Value> {
        let origin = self.pacific.origin().thread_id.clone().context("this only works from a thread")?;
        let own = self.pacific.resolve_thread(&origin).await?;
        let space = own.coordinator_id.clone().unwrap_or(own.id);
        let threads: Vec<Thread> = self
            .pacific
            .threads()
            .await?
            .into_iter()
            .filter(|thread| thread.id == space || thread.is_thread_of(&space))
            .collect();
        let mut found: Vec<(&Thread, &pacific_proto::ThreadArtifact)> =
            threads.iter().flat_map(|thread| thread.artifacts.iter().map(move |a| (thread, a))).collect();
        found.sort_by_key(|(_, artifact)| std::cmp::Reverse(artifact.at));
        let Some(wanted) = args.artifact.as_deref().map(str::trim).filter(|a| !a.is_empty()) else {
            return Ok(json!({
                "artifacts": found.iter().map(|(thread, artifact)| json!({
                    "id": artifact.id,
                    "title": artifact.title,
                    "savedAt": artifact.at,
                    "threadId": thread.id,
                    "thread": thread.title,
                    "yours": thread.id == origin,
                })).collect::<Vec<_>>()
            }));
        };
        let (thread, artifact) = found
            .iter()
            .find(|(_, a)| a.id == wanted)
            .or_else(|| found.iter().find(|(_, a)| a.title.eq_ignore_ascii_case(wanted)))
            .with_context(|| format!("no artifact {wanted:?} in this space (omit `artifact` to list them)"))?;
        self.pacific
            .call(
                methods::READ_ARTIFACT,
                json!({ "chatId": thread.id, "id": artifact.id, "targetDeviceId": thread.device_id }),
            )
            .await
    }
}
