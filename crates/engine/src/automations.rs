//! Owner-scoped automation API. Only the runtime dispatcher can claim or report.
use std::time::Duration;

use pacific_proto::Thread;
use pacific_rpc::{Caller, RpcError, RpcReply, parse_params};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{EdgeConfig, WorkspaceHost};

mod dispatch;
pub(crate) use dispatch::start;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Call {
    chat_id: Option<String>,
    action: String,
    body: Value,
}

pub(crate) async fn call(ws: &WorkspaceHost, params: Value) -> Result<RpcReply, RpcError> {
    let Call {
        chat_id,
        action,
        mut body,
    } = parse_params(params)?;
    if !matches!(
        action.as_str(),
        "create"
            | "list"
            | "get"
            | "update"
            | "run"
            | "pause"
            | "resume"
            | "delete"
            | "runs"
            | "cancel"
            | "rotate_webhook"
    ) || !body.is_object()
    {
        return Err(RpcError::BadParams(
            "Invalid automation action or arguments".into(),
        ));
    }
    let edge = ws
        .edge()
        .ok_or_else(|| RpcError::Failed("Sign in to use automations".into()))?;
    if action == "create" {
        let origin = match pacific_rpc::caller() {
            Caller::Agent { thread } => thread,
            _ => chat_id,
        };
        let target = if body["threadMode"] == "existing" {
            body["threadId"].as_str()
        } else {
            None
        };
        let thread = target
            .or(origin.as_deref())
            .map(|id| ws.thread(id))
            .transpose()
            .map_err(|e| RpcError::Failed(e.to_string()))?
            .flatten();
        inherit(&mut body, thread.as_ref(), ws);
    }
    let value = Api::new(edge.clone(), ws.org_id())
        .post(&action, &body)
        .await
        .map_err(|e| RpcError::Failed(e.to_string()))?;
    RpcReply::value(&value)
}

// A delegated subagent has a parent instead of a coordinatorId. Resolve
// the enclosing Space without inheriting a different project's coordinator.
fn coordinator(ws: &WorkspaceHost, thread: &Thread) -> Option<String> {
    if thread.is_coordinator() {
        return Some(thread.id.clone());
    }
    let mut parent = thread.parent_thread_id.clone();
    let mut coordinator = thread.coordinator_id.clone();
    let mut seen = std::collections::HashSet::new();
    while coordinator.is_none()
        && let Some(id) = parent
    {
        if !seen.insert(id.clone()) {
            break;
        }
        let row = ws.thread(&id).ok().flatten()?;
        if row.space_id != thread.space_id {
            break;
        }
        if row.is_coordinator() {
            return Some(id);
        }
        coordinator = row.coordinator_id;
        parent = row.parent_thread_id;
    }
    coordinator
}

fn inherit(body: &mut Value, origin: Option<&Thread>, ws: &WorkspaceHost) {
    let fields = body.as_object_mut().expect("checked object");
    let device = origin.map_or(ws.device_id(), |t| t.device_id.as_str());
    fields.entry("deviceId").or_insert_with(|| {
        json!(if pacific_proto::is_cloud_device(device, "") {
            "cloud"
        } else {
            device
        })
    });
    if let Some(t) = origin {
        if let Some(project) = &t.space_id {
            fields.entry("projectId").or_insert_with(|| json!(project));
        }
        if fields.get("projectId").and_then(Value::as_str) == t.space_id.as_deref()
            && let Some(space) = coordinator(ws, t)
        {
            fields.entry("spaceId").or_insert_with(|| json!(space));
        }
        if let Some(config) = &t.config {
            fields
                .entry("harness")
                .or_insert_with(|| json!(config.harness));
            if fields["harness"] == config.harness.as_str()
                && let Some(model) = &config.model
            {
                fields.entry("model").or_insert_with(|| json!(model));
            }
        }
    }
    fields.entry("threadMode").or_insert_with(|| json!("new"));
    fields.entry("enabled").or_insert_with(|| json!(true));
}

#[derive(Clone)]
struct Api {
    edge: EdgeConfig,
    org: String,
    http: reqwest::Client,
}

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
struct ApiError {
    status: Option<reqwest::StatusCode>,
    message: String,
}

impl ApiError {
    fn transport(e: impl ToString) -> Self {
        Self {
            status: None,
            message: e.to_string(),
        }
    }
}

impl Api {
    fn new(edge: EdgeConfig, org: &str) -> Self {
        Self {
            edge,
            org: org.into(),
            http: reqwest::Client::new(),
        }
    }

    async fn post(&self, action: &str, body: &Value) -> Result<Value, ApiError> {
        tokio::time::timeout(Duration::from_secs(20), async {
            let mut url = reqwest::Url::parse(&self.edge.url).map_err(ApiError::transport)?;
            url.path_segments_mut()
                .map_err(|_| ApiError::transport("Invalid Edge URL"))?
                .pop_if_empty()
                .extend(["automations", &self.org, action]);
            let bearer = self.edge.bearer().await.map_err(ApiError::transport)?;
            let response = self
                .http
                .post(url)
                .bearer_auth(bearer)
                .json(body)
                .send()
                .await
                .map_err(ApiError::transport)?;
            let status = response.status();
            if !status.is_success() {
                let value = response.json::<Value>().await.unwrap_or_default();
                let detail = value["error"]
                    .as_str()
                    .or_else(|| value["message"].as_str())
                    .unwrap_or("Automation request failed");
                return Err(ApiError {
                    status: Some(status),
                    message: format!("{detail} ({status})"),
                });
            }
            response.json().await.map_err(ApiError::transport)
        })
        .await
        .map_err(ApiError::transport)?
    }
}
