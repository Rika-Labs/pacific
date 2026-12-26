//! Drive is scoped to this workspace's signed-in user. Only the engine holds
//! the bearer. Agents get a closed set of file operations, never a URL.
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use pacific_proto::{Thread, ThreadArtifact};
use pacific_rpc::{RpcError, RpcReply};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Auth, WorkspaceHost, http_error::describe_http_error};

const MAX_JSON_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct Drive {
    http: OnceLock<reqwest::Client>,
    auth: OnceLock<Auth>,
    pub(crate) wake: Arc<tokio::sync::Notify>,
    pub(crate) transfer: tokio::sync::Mutex<()>,
    local: Mutex<()>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("Drive HTTP {0}: {1}")]
    Http(u16, String),
    #[error("Drive: {0}")]
    Other(String),
}

impl Drive {
    pub(crate) fn lock_local(&self) -> std::sync::MutexGuard<'_, ()> {
        self.local
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn attach_auth(&self, auth: Auth) {
        let _ = self.auth.set(auth);
    }

    pub(crate) async fn post(
        &self,
        ws: &WorkspaceHost,
        action: &str,
        body: &Value,
    ) -> Result<Value, Error> {
        if !matches!(
            action,
            "list" | "search" | "read" | "write" | "mkdir" | "move" | "delete"
        ) {
            return Err(Error::Other("unknown operation".into()));
        }
        let edge = ws
            .edge()
            .ok_or_else(|| Error::Other("sign in to use Drive".into()))?;
        let payload = serde_json::to_vec(body).map_err(|e| Error::Other(e.to_string()))?;
        if payload.len() > MAX_JSON_BYTES {
            return Err(Error::Http(
                413,
                "Drive accepts up to 8 MiB of JSON, including base64 and metadata".into(),
            ));
        }
        // EdgeConfig uses Auth::access_token, including its enrolled runner
        // token on Cloud. Fetch it for each attempt so retries see refreshes.
        let token = edge
            .bearer()
            .await
            .map_err(|err| Error::Other(err.to_string()))?;
        // A retry may outlive a sign-out or account switch.
        if let Some(auth) = self.auth.get()
            && (auth.user_id().as_deref() != Some(ws.user_id())
                || ((auth.workos_enabled() || auth.is_runner())
                    && auth.state().org_id() != Some(ws.org_id())))
        {
            return Err(Error::Other("workspace session changed".into()));
        }
        let mut url = reqwest::Url::parse(&edge.url).map_err(|e| Error::Other(e.to_string()))?;
        url.path_segments_mut()
            .map_err(|_| Error::Other("invalid Edge URL".into()))?
            .pop_if_empty()
            .extend(["drive", ws.org_id(), action]);
        let http = self.http.get_or_init(reqwest::Client::new);
        let reply = http
            .post(url)
            .bearer_auth(token)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(payload)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| Error::Other(describe_http_error(e)))?;
        let status = reply.status();
        let result = reply.json::<Value>().await;
        if !status.is_success() {
            let data = result.unwrap_or_default();
            let message = data["message"]
                .as_str()
                .or_else(|| data["error"].as_str())
                .unwrap_or_else(|| status.canonical_reason().unwrap_or("request failed"));
            return Err(Error::Http(status.as_u16(), message.to_owned()));
        }
        result.map_err(|_| Error::Other("invalid response".into()))
    }
}

// Space threads can run in another checkout, even on another device. The
// coordinator's project owns the document in both cases.
pub(crate) fn folder(ws: &WorkspaceHost, thread: &Thread) -> String {
    let coordinator = thread
        .coordinator_id
        .as_deref()
        .and_then(|id| ws.thread(id).ok().flatten())
        .filter(Thread::is_coordinator);
    let owner = coordinator.as_ref().unwrap_or(thread);
    let Some(project_id) = owner.space_id.as_deref() else {
        return "Threads".to_owned();
    };
    let project = ws.space(project_id).ok().flatten();
    let name = project
        .as_ref()
        .map(|p| p.display_name())
        .unwrap_or(project_id);
    let base = format!("Projects/{}", segment(name, "Project"));
    if !owner.is_coordinator() && thread.coordinator_id.is_none() {
        return format!("{base}/threads");
    }
    let label = if owner.is_coordinator() {
        owner.title.as_deref().unwrap_or(&owner.id)
    } else {
        thread.coordinator_id.as_deref().unwrap_or("Space")
    };
    let space = segment(label, "Space");
    let suffix = if thread.coordinator_id.is_some() {
        "/threads"
    } else {
        ""
    };
    format!("{base}/spaces/{space}{suffix}")
}

fn segment(raw: &str, fallback: &str) -> String {
    let name: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || r#"/\:*?"<>|"#.contains(c) {
                '-'
            } else {
                c
            }
        })
        .scan(0, |bytes, c| {
            *bytes += c.len_utf8();
            (*bytes <= 96).then_some(c)
        })
        .collect();
    let clean = name.trim_matches(|c: char| c.is_whitespace() || c == '.');
    if clean.is_empty() {
        fallback.to_owned()
    } else {
        clean.to_owned()
    }
}

pub(crate) fn artifact_path(ws: &WorkspaceHost, thread: &Thread, a: &ThreadArtifact) -> String {
    let title = segment(&a.title, "Document");
    format!("{}/{}-{}.md", folder(ws, thread), title, a.id)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    chat_id: String,
    action: String,
    body: Value,
}

fn valid_path(path: &str) -> bool {
    path.split('/').all(|s| {
        !matches!(s, "" | "." | "..") && !s.contains('\\') && !s.chars().any(char::is_control)
    })
}

fn prepare(ws: &WorkspaceHost, mut request: Request) -> Result<(String, Value), RpcError> {
    let bad = |message: &str| RpcError::BadParams(message.into());
    let body = request
        .body
        .as_object_mut()
        .ok_or_else(|| bad("expected a Drive object"))?;
    let allowed: &[&str] = match request.action.as_str() {
        "list" => &["path"],
        "search" => &["query", "path"],
        "read" => &["id", "path"],
        "write" => &["name", "path", "text", "base64", "mime", "rev", "requestId"],
        "delete" => &["path", "rev"],
        "move" => &["path", "to", "rev"],
        "mkdir" => &["path"],
        _ => return Err(bad("unknown Drive operation")),
    };
    if body.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(bad("unexpected Drive argument"));
    }
    if request.action == "read" && body.contains_key("path") == body.contains_key("id") {
        return Err(bad("provide either id or path"));
    }
    if request.action == "write" {
        if let Some(name) = body.remove("name") {
            let name = name
                .as_str()
                .filter(|s| !s.contains('/'))
                .ok_or_else(|| bad("invalid filename"))?;
            if body.contains_key("path") {
                return Err(bad("provide either name or path"));
            }
            let thread = ws
                .thread(&request.chat_id)
                .map_err(|e| RpcError::Failed(e.to_string()))?
                .ok_or_else(|| bad("unknown thread"))?;
            body.insert(
                "path".into(),
                json!(format!("{}/{name}", folder(ws, &thread))),
            );
        }
        if body.contains_key("text") == body.contains_key("base64") {
            return Err(bad("provide either text or base64"));
        }
        body.insert("threadId".into(), json!(request.chat_id));
    }
    if matches!(
        request.action.as_str(),
        "mkdir" | "move" | "delete" | "write"
    ) && !body.contains_key("path")
        || request.action == "move" && !body.contains_key("to")
    {
        return Err(bad("missing Drive path"));
    }
    for key in ["path", "to"] {
        if let Some(value) = body.get(key) {
            let path = value.as_str().ok_or_else(|| bad("expected a Drive path"))?;
            if !(valid_path(path)
                || path.is_empty() && matches!(request.action.as_str(), "list" | "search"))
            {
                return Err(bad(
                    "use a relative Drive path without empty, '.' or '..' components",
                ));
            }
        }
    }
    Ok((request.action, request.body))
}

pub(crate) async fn dispatch(ws: &WorkspaceHost, params: Value) -> Result<RpcReply, RpcError> {
    let request = serde_json::from_value(params).map_err(|e| RpcError::BadParams(e.to_string()))?;
    let (action, body) = prepare(ws, request)?;
    let result = ws
        .drive()
        .post(ws, &action, &body)
        .await
        .map_err(|e| RpcError::Failed(e.to_string()))?;
    Ok(RpcReply::Value(result))
}
