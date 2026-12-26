//! Drive and Automations are independent of the session's execution device.
//! Use the signed-in account directly, including during a machine handoff.
use pacific_proto::workspace_services::Service;
use serde_json::{Value as Json, json};
use zgx_script::{ScriptHost, Value};

use crate::{auth, plugins};

pub fn install(host: &ScriptHost) {
    for service in [Service::Drive, Service::Automations] {
        for &action in service.actions() {
            let name = format!("{}.{action}", service.root());
            host.async_action(name, move |args| {
                // Every action in either service can access private account data.
                let allowed = match service {
                    Service::Drive => plugins::preview::refuse("drive."),
                    Service::Automations => plugins::preview::refuse("automations."),
                };
                let account = auth::signed_in();
                async move {
                    allowed?;
                    let identity = account.ok_or("signed_out")?;
                    let org = identity.1.as_deref().ok_or("no_workspace")?;
                    let path = format!("/{}/{}/{action}", service.root(), auth::encode_path(org));
                    let body = match plugins::value_json(&args) {
                        Json::Null => json!({}),
                        Json::Array(a) if a.is_empty() => json!({}),
                        v @ Json::Object(_) => v,
                        _ => return Err("Expected a request object.".into()),
                    };
                    let (status, result) = auth::edge("POST", path, Some(body)).await?;
                    if auth::signed_in().as_ref() != Some(&identity) {
                        return Err("workspace_changed".into());
                    }
                    validate_reply(status, &result)?;
                    Ok(plugins::json_value(&result))
                }
            });
        }
    }
}

fn validate_reply(status: u16, result: &Json) -> Result<(), String> {
    if (200..300).contains(&status) {
        return if result.is_object() {
            Ok(())
        } else {
            Err("Unexpected reply from Pacific's servers.".into())
        };
    }
    let reason = result["message"]
        .as_str()
        .or_else(|| result["error"].as_str())
        .unwrap_or("Couldn't complete the request.");
    Err(format!("{status} {reason}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflicts_are_distinguishable_from_connectivity_failures() {
        let err = validate_reply(
            409,
            &json!({ "error": "conflict", "message": "File changed" }),
        )
        .unwrap_err();
        assert_eq!(err, "409 File changed");
    }

    #[test]
    fn malformed_responses_cannot_confirm_a_write() {
        assert!(validate_reply(200, &Json::Null).is_err());
        assert!(validate_reply(200, &json!({"ok": true})).is_ok());
    }
}
