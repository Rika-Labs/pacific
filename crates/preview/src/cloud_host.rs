use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const PLATFORM_ENV: &str = "PACIFIC_DEVICE_PLATFORM";
const HOST_CLI_TIMEOUT: Duration = Duration::from_secs(10);

/// Additive preview entry descriptor carrying an optional stable Cloud HTTPS URL
/// (e.g. Boat `https://<sub->-<port>.on.boat.dev?_token=...`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewEntry {
    pub port: u16,
    pub local_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
}

/// Returns true when running inside a Pacific Cloud VM (`PACIFIC_DEVICE_PLATFORM=cloud`).
pub fn is_cloud_platform() -> bool {
    std::env::var(PLATFORM_ENV).is_ok_and(|v| v.eq_ignore_ascii_case("cloud"))
}

/// Thread-safe cache of Cloud HTTPS preview URLs (`port -> public_url`).
/// Reusing the cached URL across stop/resume avoids re-calling Boat's host API
/// and preserves stable `https://<sub->-<port>.on.boat.dev?_token=...` links.
#[derive(Clone, Default)]
pub struct CloudPreviewPublisher {
    cache: Arc<Mutex<HashMap<u16, String>>>,
}

impl CloudPreviewPublisher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cached(&self, port: u16) -> Option<String> {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&port)
            .cloned()
    }

    pub fn remember(&self, port: u16, url: impl Into<String>) {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(port, url.into());
    }

    pub fn forget(&self, port: u16) {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&port);
    }

    pub fn snapshot(&self) -> HashMap<u16, String> {
        self.cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Annotates a local URL with its cached `public_url` (if any).
    pub fn entry_for(&self, port: u16, local_url: impl Into<String>) -> PreviewEntry {
        PreviewEntry {
            port,
            local_url: local_url.into(),
            public_url: self.cached(port),
        }
    }

    /// Publishes `port` via Edge `POST /cloud/{org}/sessions/{chat}/host-port`,
    /// falling back to Boat's local `host <port> --localhost` CLI if present in `$PATH`.
    /// Returns the cached URL immediately if already published.
    pub async fn publish(
        &self,
        edge_url: Option<&str>,
        org_id: Option<&str>,
        chat_id: Option<&str>,
        bearer_token: Option<&str>,
        port: u16,
        title: Option<&str>,
    ) -> Option<String> {
        if let Some(existing) = self.cached(port) {
            return Some(existing);
        }
        if let (Some(edge), Some(org), Some(chat), Some(token)) =
            (edge_url, org_id, chat_id, bearer_token)
            && let Some(url) = publish_via_edge(edge, org, chat, token, port, title).await
        {
            self.remember(port, url.clone());
            return Some(url);
        }
        if let Some(url) = try_local_boat_host(port).await {
            self.remember(port, url.clone());
            return Some(url);
        }
        None
    }
}

async fn publish_via_edge(
    edge_url: &str,
    org_id: &str,
    chat_id: &str,
    bearer_token: &str,
    port: u16,
    title: Option<&str>,
) -> Option<String> {
    let base = edge_url.trim_end_matches('/');
    let url = format!("{base}/cloud/{org_id}/sessions/{chat_id}/host-port");
    let mut body = serde_json::json!({ "port": port });
    if let Some(title) = title.filter(|t| !t.trim().is_empty()) {
        body["title"] = serde_json::Value::String(title.to_owned());
    }
    let client = reqwest::Client::builder()
        .timeout(HOST_CLI_TIMEOUT)
        .build()
        .ok()?;
    let resp = client
        .post(url)
        .bearer_auth(bearer_token)
        .json(&body)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: serde_json::Value = resp.json().await.ok()?;
    json.get("url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
        .map(str::to_owned)
}

/// Extracts the first `https://...` (or `http://...`) URL from Boat's `host` CLI output.
pub fn parse_boat_host_url(output: &str) -> Option<String> {
    for token in output.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | ']'));
        if (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
            && trimmed.len() > "https://x".len()
        {
            return Some(trimmed.to_owned());
        }
    }
    None
}

/// Attempts to expose `port` using Boat's local `host <port> --localhost` binary if installed.
pub async fn try_local_boat_host(port: u16) -> Option<String> {
    let fut = tokio::process::Command::new("host")
        .args([&port.to_string(), "--localhost"])
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(HOST_CLI_TIMEOUT, fut).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    parse_boat_host_url(&stdout).or_else(|| {
        let stderr = String::from_utf8_lossy(&out.stderr);
        parse_boat_host_url(&stderr)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_entry_omits_public_url_when_none() {
        let entry = PreviewEntry {
            port: 5173,
            local_url: "http://127.0.0.1:5173".into(),
            public_url: None,
        };
        let json = serde_json::to_value(&entry).unwrap();
        assert_eq!(json["port"], 5173);
        assert_eq!(json["localUrl"], "http://127.0.0.1:5173");
        assert!(json.get("publicUrl").is_none());

        let hosted = PreviewEntry {
            port: 5173,
            local_url: "http://127.0.0.1:5173".into(),
            public_url: Some("https://abc-5173.on.boat.dev?_token=tok123".into()),
        };
        let roundtrip: PreviewEntry =
            serde_json::from_str(&serde_json::to_string(&hosted).unwrap()).unwrap();
        assert_eq!(roundtrip, hosted);
    }

    #[test]
    fn publisher_caches_and_forgets_urls() {
        let publisher = CloudPreviewPublisher::new();
        assert!(publisher.cached(3000).is_none());
        publisher.remember(3000, "https://sub-3000.on.boat.dev?_token=a");
        assert_eq!(
            publisher.cached(3000).as_deref(),
            Some("https://sub-3000.on.boat.dev?_token=a")
        );
        let entry = publisher.entry_for(3000, "http://127.0.0.1:3000");
        assert_eq!(
            entry.public_url.as_deref(),
            Some("https://sub-3000.on.boat.dev?_token=a")
        );
        publisher.forget(3000);
        assert!(publisher.cached(3000).is_none());
    }

    #[test]
    fn parses_boat_host_cli_url() {
        let out = "Exposing port 5173 at https://my-vm-5173.on.boat.dev?_token=xyz999\n";
        assert_eq!(
            parse_boat_host_url(out).as_deref(),
            Some("https://my-vm-5173.on.boat.dev?_token=xyz999")
        );
        assert!(parse_boat_host_url("no url here").is_none());
    }
}
