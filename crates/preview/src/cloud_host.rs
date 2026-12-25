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
    /// falling back to Boat's local `host <port> --localhost` CLI only when Edge is
    /// unavailable (not when Edge refuses the request).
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
        self.publish_with_fallback(
            edge_url,
            org_id,
            chat_id,
            bearer_token,
            port,
            title,
            || try_local_boat_host(port),
        )
        .await
    }

    async fn publish_with_fallback<F, Fut>(
        &self,
        edge_url: Option<&str>,
        org_id: Option<&str>,
        chat_id: Option<&str>,
        bearer_token: Option<&str>,
        port: u16,
        title: Option<&str>,
        fallback: F,
    ) -> Option<String>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Option<String>>,
    {
        if let Some(existing) = self.cached(port) {
            return Some(existing);
        }
        if let (Some(edge), Some(org), Some(chat), Some(token)) =
            (edge_url, org_id, chat_id, bearer_token)
        {
            match publish_via_edge(edge, org, chat, token, port, title).await {
                EdgePublish::Published(url) => {
                    self.remember(port, url.clone());
                    return Some(url);
                }
                EdgePublish::Refused => return None,
                EdgePublish::Unavailable => {}
            }
        }
        if let Some(url) = fallback().await {
            self.remember(port, url.clone());
            return Some(url);
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EdgePublish {
    Published(String),
    Unavailable,
    Refused,
}

pub fn is_reserved_boat_port(port: u16) -> bool {
    matches!(port, 22 | 6080 | 8090 | 8911) || (47984..=48010).contains(&port)
}

pub fn is_privileged_or_reserved_boat_port(port: u16) -> bool {
    port < 1024 || is_reserved_boat_port(port)
}

fn is_valid_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && label
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && label
            .as_bytes()
            .last()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Strictly validates a Cloud HTTPS preview URL:
/// - must parse cleanly with `reqwest::Url::parse`
/// - scheme must be `https`
/// - no username or password
/// - no control characters or ASCII whitespace
/// - must be a domain hostname ending in `.on.boat.dev` with valid DNS labels
///   (rejects `localhost` and IP literals)
/// - bounded length (<= 1024)
pub fn validate_public_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 1024 {
        return None;
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_ascii_whitespace())
    {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    let host = parsed.domain()?.to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return None;
    }
    let sub = host.strip_suffix(".on.boat.dev")?;
    if sub.is_empty() || !sub.split('.').all(is_valid_dns_label) {
        return None;
    }
    Some(trimmed.to_owned())
}

async fn publish_via_edge(
    edge_url: &str,
    org_id: &str,
    chat_id: &str,
    bearer_token: &str,
    port: u16,
    title: Option<&str>,
) -> EdgePublish {
    if is_privileged_or_reserved_boat_port(port) {
        return EdgePublish::Refused;
    }
    let Ok(mut url) = reqwest::Url::parse(edge_url) else {
        return EdgePublish::Unavailable;
    };
    {
        let Ok(mut segments) = url.path_segments_mut() else {
            return EdgePublish::Unavailable;
        };
        segments.pop_if_empty();
        segments.push("cloud");
        segments.push(org_id);
        segments.push("sessions");
        segments.push(chat_id);
        segments.push("host-port");
    }
    let mut body = serde_json::json!({ "port": port });
    if let Some(title) = title.filter(|t| !t.trim().is_empty()) {
        body["title"] = serde_json::Value::String(title.to_owned());
    }
    let Ok(client) = reqwest::Client::builder().timeout(HOST_CLI_TIMEOUT).build() else {
        return EdgePublish::Unavailable;
    };
    let Ok(resp) = client
        .post(url)
        .bearer_auth(bearer_token)
        .json(&body)
        .send()
        .await
    else {
        return EdgePublish::Unavailable;
    };
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return match status {
            501 | 502 | 503 | 504 => EdgePublish::Unavailable,
            400 | 401 | 403 | 404 | 422 => EdgePublish::Refused,
            _ => EdgePublish::Refused,
        };
    }
    let Ok(json): Result<serde_json::Value, _> = resp.json().await else {
        return EdgePublish::Refused;
    };
    match json
        .get("url")
        .and_then(|v| v.as_str())
        .and_then(validate_public_url)
    {
        Some(url) => EdgePublish::Published(url),
        None => EdgePublish::Refused,
    }
}

/// Extracts the first validated `https://*.on.boat.dev` URL from Boat's `host` CLI output.
pub fn parse_boat_host_url(output: &str) -> Option<String> {
    for token in output.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | ']'));
        if let Some(valid) = validate_public_url(trimmed)
            && let Ok(parsed) = reqwest::Url::parse(&valid)
            && parsed
                .host_str()
                .is_some_and(|h| h.ends_with(".on.boat.dev"))
        {
            return Some(valid);
        }
    }
    None
}

/// Attempts to expose `port` using Boat's local `host <port> --localhost` binary if installed.
/// Avoids colliding with the standard DNS `host` utility by checking known Boat binary paths
/// and validating output specifically contains an `https://*.on.boat.dev` URL.
pub async fn try_local_boat_host(port: u16) -> Option<String> {
    if is_privileged_or_reserved_boat_port(port) {
        return None;
    }
    const BOAT_HOST_CANDIDATES: &[&str] = &[
        "/usr/local/bin/host",
        "/opt/homebrew/bin/host",
    ];
    let bin = BOAT_HOST_CANDIDATES
        .iter()
        .map(std::path::Path::new)
        .find(|p| p.is_file())?;
    let fut = tokio::process::Command::new(bin)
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
        assert!(parse_boat_host_url("https://evil.example.com/foo").is_none());
    }

    #[test]
    fn validates_public_urls_and_blocks_reserved_boat_ports() {
        assert!(validate_public_url("https://abc-5173.on.boat.dev?_token=tok").is_some());
        assert!(validate_public_url("http://abc-5173.on.boat.dev").is_none());
        assert!(validate_public_url("https://user:pass@abc-5173.on.boat.dev").is_none());
        assert!(validate_public_url("https://abc-5173.on.boat.dev/a b").is_none());
        assert!(validate_public_url("https://abc-5173.on.boat.dev/\nfoo").is_none());
        assert!(validate_public_url("https://on.boat.dev").is_none());
        assert!(validate_public_url("https://.on.boat.dev").is_none());
        assert!(validate_public_url("https://localhost:5173").is_none());
        assert!(validate_public_url("https://127.0.0.1:5173").is_none());
        assert!(validate_public_url("https://[::1]:5173").is_none());
        assert!(validate_public_url("https://evil.example.com").is_none());
        // Malformed DNS labels rejected
        assert!(validate_public_url("https://-abc.on.boat.dev").is_none());
        assert!(validate_public_url("https://abc-.on.boat.dev").is_none());
        assert!(validate_public_url("https://a..b.on.boat.dev").is_none());
        assert!(validate_public_url("https://a_b.on.boat.dev").is_none());
        let label_63 = "a".repeat(63);
        let label_64 = "a".repeat(64);
        assert!(validate_public_url(&format!("https://{label_63}.on.boat.dev")).is_some());
        assert!(validate_public_url(&format!("https://{label_64}.on.boat.dev")).is_none());
        assert!(validate_public_url("https://my-app.sub-1.on.boat.dev?_token=tok").is_some());
        assert!(validate_public_url("https://ABC-5173.on.boat.dev?_token=tok").is_some());
        assert!(is_reserved_boat_port(22));
        assert!(is_reserved_boat_port(6080));
        assert!(is_reserved_boat_port(8090));
        assert!(is_reserved_boat_port(8911));
        assert!(is_reserved_boat_port(47984));
        assert!(is_reserved_boat_port(48010));
        assert!(!is_reserved_boat_port(5173));
        assert!(!is_reserved_boat_port(3000));
        assert!(is_privileged_or_reserved_boat_port(0));
        assert!(is_privileged_or_reserved_boat_port(80));
        assert!(is_privileged_or_reserved_boat_port(1023));
        assert!(!is_privileged_or_reserved_boat_port(1024));
        assert!(!is_privileged_or_reserved_boat_port(5173));
    }

    async fn spawn_fixed_status_server(status: u16, body: &'static str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status} Test\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn edge_refused_does_not_fall_back_to_local_boat_host() {
        for status in [400, 401, 403, 404, 422] {
            let edge_url = spawn_fixed_status_server(status, r#"{"error":"refused"}"#).await;
            let publisher = CloudPreviewPublisher::new();
            let fallback_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let called = fallback_called.clone();
            let res = publisher
                .publish_with_fallback(
                    Some(&edge_url),
                    Some("org-1"),
                    Some("chat-1"),
                    Some("tok"),
                    5173,
                    Some("dev"),
                    move || async move {
                        called.store(true, std::sync::atomic::Ordering::SeqCst);
                        Some("https://fallback-5173.on.boat.dev?_token=x".to_owned())
                    },
                )
                .await;
            assert!(res.is_none(), "status {status} should return None");
            assert!(
                !fallback_called.load(std::sync::atomic::Ordering::SeqCst),
                "status {status} must NOT fall back to local boat host"
            );
            assert!(publisher.cached(5173).is_none());
        }
    }

    #[tokio::test]
    async fn edge_unavailable_falls_back_to_local_boat_host() {
        for status in [501, 502, 503, 504] {
            let edge_url = spawn_fixed_status_server(status, r#"{"error":"unavailable"}"#).await;
            let publisher = CloudPreviewPublisher::new();
            let fallback_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let called = fallback_called.clone();
            let res = publisher
                .publish_with_fallback(
                    Some(&edge_url),
                    Some("org-1"),
                    Some("chat-1"),
                    Some("tok"),
                    5173,
                    Some("dev"),
                    move || async move {
                        called.store(true, std::sync::atomic::Ordering::SeqCst);
                        Some("https://fallback-5173.on.boat.dev?_token=x".to_owned())
                    },
                )
                .await;
            assert_eq!(
                res.as_deref(),
                Some("https://fallback-5173.on.boat.dev?_token=x"),
                "status {status} should fall back"
            );
            assert!(fallback_called.load(std::sync::atomic::Ordering::SeqCst));
        }

        // Valid 200 publishes without invoking fallback
        let edge_url = spawn_fixed_status_server(
            200,
            r#"{"url":"https://edge-5173.on.boat.dev?_token=edge"}"#,
        )
        .await;
        let publisher = CloudPreviewPublisher::new();
        let fallback_called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let called = fallback_called.clone();
        let res = publisher
            .publish_with_fallback(
                Some(&edge_url),
                Some("org-1"),
                Some("chat-1"),
                Some("tok"),
                5173,
                Some("dev"),
                move || async move {
                    called.store(true, std::sync::atomic::Ordering::SeqCst);
                    Some("https://fallback-5173.on.boat.dev?_token=x".to_owned())
                },
            )
            .await;
        assert_eq!(
            res.as_deref(),
            Some("https://edge-5173.on.boat.dev?_token=edge")
        );
        assert!(!fallback_called.load(std::sync::atomic::Ordering::SeqCst));
    }
}
