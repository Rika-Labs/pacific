//! File the final, public plan once the provider has completed the turn.
use super::{Inner, lock};
use crate::{EngineError, coordination::Artifacts};
use pacific_doc::MessagePart;
use pacific_proto::{
    AgentEvent, THREAD_ARTIFACT_MAX_TITLE_CHARS, ThreadArtifact, delegation::REPLY_PART,
    proposed_plan,
};

pub(super) fn for_journal(event: &mut AgentEvent, parts: &[MessagePart], space: bool) {
    match event {
        AgentEvent::TextDelta { text } => {
            let previous = match parts.last() {
                Some(MessagePart::Text { text, .. }) => text.as_str(),
                _ => "",
            };
            proposed_plan::delta(previous, text);
        }
        AgentEvent::Done { result, .. } if space => *result = None,
        AgentEvent::Reply { text, .. }
        | AgentEvent::Done {
            result: Some(text), ..
        } => {
            proposed_plan::normalize(&mut [text], false);
        }
        _ => {}
    }
}

fn document(
    parts: &[MessagePart],
    native: Option<&str>,
    space: bool,
    plan_mode: bool,
) -> Option<String> {
    // Only deliberate replies qualify in a Space. Never infer a public
    // document from provider output, internal notes or a missing reply.
    let last = parts
        .iter()
        .rev()
        .take_while(|part| {
            space || !matches!(part, MessagePart::Tool { .. } | MessagePart::Input { .. })
        })
        .find_map(|part| match part {
            MessagePart::Text { id, text }
                if (!space || id.starts_with(REPLY_PART)) && !text.trim().is_empty() =>
            {
                Some(text.as_str())
            }
            _ => None,
        })?;
    let native = native.filter(|s| !space && !s.trim().is_empty());
    let parsed = proposed_plan::parse(native.unwrap_or(last), false);
    if let Some(body) = parsed.body {
        return Some(body.to_owned());
    }
    if native.is_some() {
        let text = parsed.visible.trim();
        return (!text.is_empty()).then(|| text.to_owned());
    }
    if !plan_mode || last.contains("<proposed_plan>") || last.contains("</proposed_plan>") {
        return None;
    }
    proposed_plan::structured(last.trim_end()).map(str::to_owned)
}

fn name(text: &str, thread: Option<&str>) -> String {
    let heading = text
        .lines()
        .find_map(|line| {
            line.strip_prefix('#')?
                .trim_start_matches('#')
                .strip_prefix(' ')
        })
        .map(str::trim)
        .filter(|h| !h.is_empty() && !h.eq_ignore_ascii_case("plan"));
    let label = heading.or(thread).unwrap_or("Proposed changes");
    format!("Plan — {label}")
        .chars()
        .take(THREAD_ARTIFACT_MAX_TITLE_CHARS)
        .collect()
}

// The transcript part keeps the editable artifact key. Only a successful
// Drive write supplies a file key that can be opened from another device.
fn receipt(drive: &serde_json::Value) -> String {
    match drive["status"].as_str() {
        Some("synced")
            if let Some(file) = drive["id"].as_str().filter(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
            }) =>
        {
            format!("[Open in Drive](pacific://open/drive/{file})")
        }
        Some("conflict") => {
            "The plan changed in Drive. Your version is still in this conversation.".into()
        }
        Some("local") => "Plan saved on this device.".into(),
        _ => "Plan saved locally. Drive sync pending.".into(),
    }
}

fn save(
    artifacts: Artifacts,
    workspace: crate::workspace_host::WorkspaceHost,
    thread_id: &str,
    previous: Option<&str>,
    text: &str,
) -> Result<ThreadArtifact, EngineError> {
    let thread = workspace
        .thread(thread_id)?
        .ok_or_else(|| EngineError::Other("no such thread".into()))?;
    let title = name(text, thread.title.as_deref());
    // A reference from this thread identifies its living plan across edits.
    // A crash after saving but before committing the link can also replay
    // identical content. Never overwrite an unrelated same-named artifact.
    let existing = previous.filter(|id| thread.artifacts.iter().any(|a| a.id == *id));
    if let Some(prior) = thread
        .artifacts
        .iter()
        .rev()
        .find(|a| existing.map_or_else(|| a.title == title, |id| a.id == id))
        && artifacts.read(&workspace, thread_id, &prior.id)?.text == text
    {
        return Ok(prior.clone());
    }
    artifacts.save(&workspace, thread_id, existing, &title, text)
}

pub(super) async fn finish(
    inner: &Inner,
    thread: &str,
    parts: &mut Vec<MessagePart>,
    native: Option<&str>,
    space: bool,
    previous: &mut Option<String>,
) {
    let plan_mode = lock(&inner.last_requests)
        .get(thread)
        .is_some_and(|r| r.plan);
    let Some(text) = document(parts, native, space, plan_mode) else {
        return;
    };
    let (Some((uploads, _)), Some(workspace)) = (inner.generated_images.get(), inner.workspace())
    else {
        return;
    };
    let (thread_id, prior) = (thread.to_owned(), previous.clone());
    let artifacts = Artifacts::new(uploads.dir());
    let writer = artifacts.clone();
    let ws = workspace.clone();
    let result =
        tokio::task::spawn_blocking(move || save(writer, ws, &thread_id, prior.as_deref(), &text))
            .await
            .unwrap_or_else(|error| Err(EngineError::Other(error.to_string())));
    match result {
        Ok(artifact) => {
            let drive = artifacts
                .publish(&workspace, uploads, thread, &artifact.id)
                .await;
            parts.push(MessagePart::Text {
                id: format!("{}{}", proposed_plan::LINK_PART, artifact.id),
                text: receipt(&drive),
            });
            *previous = Some(artifact.id);
        }
        Err(error) => {
            tracing::warn!(%thread, %error, "could not save the plan");
            let detail = error.to_string().to_ascii_lowercase();
            let message = if detail.contains("409") || detail.contains("conflict") {
                "The plan changed in Drive. Your version is still in this conversation."
            } else {
                "Couldn’t save this plan to Drive. The plan is still in this conversation."
            };
            parts.push(MessagePart::Error {
                id: format!("plan-error-{}", parts.len()),
                message: message.into(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(id: &str, raw: &str) -> MessagePart {
        MessagePart::Text {
            id: id.into(),
            text: raw.into(),
        }
    }

    #[test]
    fn proposed_plan_link_prefers_the_stable_drive_file() {
        use serde_json::json;
        let synced = json!({"status":"synced","id":"stable_file-3"});
        assert_eq!(
            receipt(&synced),
            "[Open in Drive](pacific://open/drive/stable_file-3)"
        );
        for status in ["pending", "conflict", "local"] {
            assert!(!receipt(&json!({"status":status, "id":"editable"})).contains("pacific://"));
        }
        assert!(!receipt(&json!({"status":"synced","id":"a/b)"})).contains("pacific://"));
    }

    #[test]
    fn proposed_plan_only_files_the_final_public_document() {
        let plan = "# Release\n\n1. Build\n2. Verify";
        let raw = format!("<proposed_plan>{plan}</proposed_plan>");
        let reply = text("reply:one", &raw);
        let ordinary = text("t", "I will look into it.");
        let note = MessagePart::Reasoning {
            id: "note1".into(),
            text: raw.clone(),
        };
        assert_eq!(document(&[note.clone()], Some(plan), true, true), None);
        assert_eq!(
            document(&[reply.clone(), note], None, true, false),
            Some(plan.to_owned())
        );
        assert_eq!(document(&[text("t", plan)], None, false, false), None);
        assert_eq!(
            document(&[text("t", plan)], None, false, true),
            Some(plan.to_owned())
        );
        assert_eq!(
            document(&[reply, ordinary.clone()], None, false, false),
            None
        );
        assert_eq!(document(&[ordinary], None, false, true), None);
        assert_eq!(
            document(&[text("t", "Scope")], Some("Scope"), false, false),
            Some("Scope".to_owned())
        );
        assert_eq!(
            document(
                &[text("t", &format!("<proposed_plan>{plan}"))],
                None,
                false,
                true
            ),
            None
        );
        assert_eq!(name(plan, None), "Plan — Release");
        assert_eq!(
            document(
                &[text("t", "Scope")],
                Some("Scope</proposed_plan>"),
                false,
                false
            )
            .as_deref(),
            Some("Scope")
        );
        assert_eq!(
            document(
                &[text(
                    "t",
                    &format!("    <proposed_plan>{plan}</proposed_plan>")
                )],
                None,
                false,
                false
            ),
            None
        );
        let mut parts = vec![text("t", &raw)];
        pacific_doc::fold_event_into_parts(
            &mut parts,
            &AgentEvent::ToolCall {
                id: pacific_proto::LIVE_PLAN_TOOL_ID.into(),
                call: pacific_proto::ToolCall::Todo { items: vec![] },
            },
        );
        assert_eq!(document(&parts, None, false, true), None);
    }
}
