use super::{ToolDef, Tools};
use pacific_rpc::methods;
use serde_json::{Value, json};

const TOOLS: &[(&str, &str, &str)] = &[
    (
        "create_automation",
        "create",
        "Create and activate an automation. Inherits this project, Space and device. Defaults to a fresh thread on each run. Keep any returned webhookUrl private.",
    ),
    (
        "list_automations",
        "list",
        "List your automations and next run times (epoch ms).",
    ),
    ("get_automation", "get", "Read an automation by ID."),
    (
        "update_automation",
        "update",
        "Change the supplied automation fields. Supplying triggers replaces the trigger list.",
    ),
    (
        "run_automation",
        "run",
        "Queue a manual run with optional context. A local run waits for its device to come online.",
    ),
    ("pause_automation", "pause", "Pause an automation."),
    ("resume_automation", "resume", "Enable a paused automation."),
    ("delete_automation", "delete", "Delete an automation by ID."),
    (
        "list_automation_runs",
        "runs",
        "List runs, optionally for one automation. Times are epoch ms.",
    ),
    (
        "cancel_automation_run",
        "cancel",
        "Cancel a queued or running automation run by run ID.",
    ),
    (
        "rotate_automation_webhook",
        "rotate_webhook",
        "Invalidate an automation's webhook URL and return a new private URL.",
    ),
];

pub(super) fn action(name: &str) -> Option<&'static str> {
    TOOLS.iter().find(|t| t.0 == name).map(|t| t.1)
}

pub(super) fn catalog() -> Vec<ToolDef> {
    TOOLS.iter().map(|&(name, action, description)| {
        let mut properties = if matches!(action, "create" | "update") {
            json!({
                "name":{"type":"string","description":"Automation name."},
                "prompt":{"type":"string","description":"Instructions for every run."},
                "projectId":{"type":["string","null"],"description":"Project ID. Use null for projectless."},
                "spaceId":{"type":["string","null"],"description":"Space coordinator thread ID. Use null for no Space."},
                "deviceId":{"type":"string","description":"cloud or a local device UUID."},
                "harness":{"type":["string","null"],"description":"Harness slug, e.g. codex or claude-code."},
                "model":{"type":["string","null"],"description":"Model ID for the selected harness."},
                "threadMode":{"type":"string","enum":["new","standing","existing"],"description":"new for a fresh thread per run, standing to reuse one, existing to resume threadId."},
                "threadId":{"type":["string","null"],"description":"Required for existing mode."},
                "enabled":{"type":"boolean","description":"Create active by default. Set false to pause."},
                "triggers":{"description":"Manual, scheduled (cron and IANA time zone), or webhook triggers.","type":"array","minItems":1,"items":{"oneOf":[
                    {"type":"object","properties":{"type":{"enum":["manual"]}},"required":["type"],"additionalProperties":false},
                    {"type":"object","properties":{"type":{"enum":["schedule"]},"cron":{"type":"string"},"timezone":{"type":"string","description":"IANA time zone."}},"required":["type","cron","timezone"],"additionalProperties":false},
                    {"type":"object","properties":{"type":{"enum":["webhook"]}},"required":["type"],"additionalProperties":false}
                ]}}
            })
        } else { json!({}) };
        if matches!(action, "create" | "run") {
            properties["requestId"] = json!({"type":"string","description":"Reuse for retries of the same request."});
        }
        if action == "run" {
            properties["context"] = json!({"type":"string","description":"Additional context for this run only."});
        }
        if !matches!(action, "create" | "list") {
            properties["id"] = json!({"type":"string","description": if action == "cancel" {"Run ID."} else {"Automation ID."}});
        }
        let required = match action {
            "create" => vec!["name", "prompt", "triggers"],
            "list" | "runs" => vec![],
            _ => vec!["id"],
        };
        ToolDef { name, description, input_schema:json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}) }
    }).collect()
}

impl Tools {
    pub(super) async fn automation(&self, name: &str, args: Value) -> anyhow::Result<Value> {
        let action = action(name).ok_or_else(|| anyhow::anyhow!("Unknown automation tool"))?;
        let mut body = if args.is_null() { json!({}) } else { args };
        // call_rpc can reconnect and retry the same message.
        if matches!(action, "create" | "run")
            && let Some(fields) = body.as_object_mut()
        {
            fields
                .entry("requestId")
                .or_insert_with(|| json!(uuid::Uuid::new_v4()));
        }
        Ok(self
            .pacific
            .call_rpc(
                methods::AUTOMATION_CALL,
                json!({
                    "chatId":self.pacific.origin().thread_id, "action":action, "body":body
                }),
            )
            .await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Delegation, Origin, Pacific};
    use pacific_rpc::{RpcError, RpcReply, RpcService, memory_client};
    use std::sync::Arc;

    struct Echo;

    #[async_trait::async_trait]
    impl RpcService for Echo {
        async fn handle(&self, method: &str, params: Value) -> Result<RpcReply, RpcError> {
            assert_eq!(method, methods::AUTOMATION_CALL);
            RpcReply::value(&params)
        }
    }

    #[tokio::test]
    async fn automation_actions_open_to_every_role_and_preserve_arguments() {
        assert!(pacific_rpc::agent_allowed(methods::AUTOMATION_CALL));
        assert!(pacific_rpc::local_only(methods::AUTOMATION_CALL));
        for delegation in [
            Delegation::Off,
            Delegation::Parent,
            Delegation::Child,
            Delegation::Coordinator,
            Delegation::SpaceThread,
        ] {
            let origin = Origin {
                thread_id: Some("origin".into()),
                delegation,
                ..Default::default()
            };
            let tools = Tools::new(Arc::new(Pacific::with_client(
                memory_client(Arc::new(Echo)),
                origin,
            )));
            let defs = tools.list();
            for &(name, action, _) in TOOLS {
                assert!(defs.iter().any(|def| def.name == name));
                let args = match action {
                    "create" => {
                        json!({"requestId":"same","name":"daily","prompt":"test","enabled":true,"triggers":[{"type":"manual"},{"type":"webhook"},{"type":"schedule","cron":"0 9 * * *","timezone":"America/Boise"}]})
                    }
                    "list" | "runs" => json!({}),
                    "run" => json!({"id":"a","requestId":"stable","context":"test"}),
                    _ => json!({"id":"a"}),
                };
                assert_eq!(
                    tools.call(name, args.clone()).await.unwrap(),
                    json!({"chatId":"origin","action":action,"body":args})
                );
            }
            for bad in [
                json!({"type":"push"}),
                json!({"type":"schedule","cron":"* * * * *"}),
            ] {
                assert!(
                    tools
                        .call("update_automation", json!({"id":"a","triggers":[bad]}))
                        .await
                        .is_err()
                );
            }
        }
    }
}
