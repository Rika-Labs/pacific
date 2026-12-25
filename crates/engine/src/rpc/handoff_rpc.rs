use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use pacific_doc::HostHandoffMeta;
use pacific_proto::{
    CloudHostPreviewResult, HarnessId, MoveChatHostParams, MoveChatHostResult, is_cloud_device,
};
use pacific_rpc::{RpcError, RpcReply, methods, parse_params};
use serde::{Deserialize, Serialize};

use crate::EngineError;
use crate::handoff::{
    self, AppliedHandoff, NativeSessionExportRequest, NativeSessionRoots,
};
use crate::rpc::EngineRpc;

fn failed(e: EngineError) -> RpcError {
    RpcError::Failed(e.to_string())
}

const HANDOFF_APPLIED_DIR: &str = "handoff-applied";
const TARGET_ONLINE_TIMEOUT: Duration = Duration::from_secs(300);
const TURN_STOP_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn handoff_apply_lock(chat_id: &str, epoch: u64) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<std::sync::Mutex<HashMap<(String, u64), Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    let map = LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
        .entry((chat_id.to_owned(), epoch))
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

pub(crate) fn move_chat_lock(chat_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    static LOCKS: OnceLock<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
        OnceLock::new();
    let map = LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
        .entry(chat_id.to_owned())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrepareHandoffParams {
    chat_id: String,
    epoch: u64,
    #[serde(default)]
    stop_active_turn: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApplyHandoffParams {
    chat_id: String,
    epoch: u64,
    #[serde(default)]
    target_cwd: Option<String>,
    #[serde(default)]
    target_space_id: Option<String>,
    #[serde(default)]
    expected_sha256: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AbortQuiesceParams {
    chat_id: String,
    #[serde(default)]
    quiesce_gen: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostPreviewPortParams {
    chat_id: String,
    port: u16,
    #[serde(default)]
    title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AppliedHandoffSummary {
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub created_worktree: bool,
    pub unpushed_commits: u32,
    pub changed_files: u32,
    #[serde(default)]
    pub skipped_files: Vec<String>,
    pub native_session_transferred: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub manifest: handoff::HandoffManifest,
}

impl AppliedHandoffSummary {
    fn from_applied(a: &AppliedHandoff, sha256: Option<&str>) -> Self {
        Self {
            cwd: a.cwd.to_string_lossy().into_owned(),
            branch: a.branch.clone(),
            created_worktree: a.created_worktree,
            unpushed_commits: a.unpushed_commits,
            changed_files: a.changed_files,
            skipped_files: a.skipped_files.clone(),
            native_session_transferred: a.native_session_transferred,
            native_session_id: a.native_session_id.clone(),
            sha256: sha256.map(|s| s.trim().to_ascii_lowercase()),
            manifest: a.manifest.clone(),
        }
    }
}

pub(crate) fn marker_sha_matches(cached_sha: Option<&str>, expected_sha: Option<&str>) -> bool {
    let Some(expected) = expected_sha.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(cached) = cached_sha.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) else {
        return false;
    };
    if cached.len() != expected.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&a, &b) in cached.as_bytes().iter().zip(expected.as_bytes().iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

pub(crate) fn default_native_session_roots(data_dir: &Path) -> NativeSessionRoots {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".claude")));
    let cloud_codex = data_dir.join("cloud").join("codex-home");
    let codex_home = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| cloud_codex.exists().then_some(cloud_codex))
        .or_else(|| home.map(|h| h.join(".codex")));
    NativeSessionRoots {
        claude_dir,
        codex_home,
    }
}

pub(crate) fn handoff_applied_marker(data_dir: &Path, chat_id: &str, epoch: u64) -> PathBuf {
    let safe_chat: String = chat_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    data_dir
        .join(HANDOFF_APPLIED_DIR)
        .join(format!("{safe_chat}-{epoch}.json"))
}

pub(crate) fn write_handoff_applied_marker(
    data_dir: &Path,
    chat_id: &str,
    epoch: u64,
    applied: &AppliedHandoff,
    sha256: Option<&str>,
) {
    let marker = handoff_applied_marker(data_dir, chat_id, epoch);
    let Some(parent) = marker.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let summary = AppliedHandoffSummary::from_applied(applied, sha256);
    let Ok(bytes) = serde_json::to_vec_pretty(&summary) else {
        return;
    };
    let Ok(mut tmp) = tempfile::NamedTempFile::new_in(parent) else {
        return;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tmp
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    use std::io::Write;
    if tmp.write_all(&bytes).is_ok() && tmp.as_file().sync_all().is_ok() {
        let _ = tmp.persist(&marker);
    }
}

pub(crate) fn read_handoff_applied_marker(
    data_dir: &Path,
    chat_id: &str,
    epoch: u64,
) -> Option<AppliedHandoffSummary> {
    let bytes = std::fs::read(handoff_applied_marker(data_dir, chat_id, epoch)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn native_export_request(
    chat: &pacific_proto::Thread,
    cwd: &Path,
    data_dir: &Path,
) -> Option<NativeSessionExportRequest> {
    let session_id = chat.harness_session_id.as_deref().filter(|s| !s.is_empty())?;
    let harness_slug = chat
        .harness_session_harness
        .as_deref()
        .or_else(|| chat.config.as_ref().map(|c| c.harness.as_str()))?;
    if !matches!(harness_slug, "claude-code" | "codex") {
        return None;
    }
    let roots = default_native_session_roots(data_dir);
    Some(NativeSessionExportRequest {
        harness: harness_slug.to_owned(),
        session_id: session_id.to_owned(),
        from_cwd: chat
            .harness_session_cwd
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| cwd.to_path_buf()),
        claude_dir: roots.claude_dir,
        codex_home: roots.codex_home,
    })
}

fn device_label(workspace: &crate::workspace_host::WorkspaceHost, device_id: &str) -> String {
    if let Ok(devices) = workspace.read_devices()
        && let Some(d) = devices.iter().find(|d| d.id == device_id)
        && !d.name.trim().is_empty()
    {
        return d.name.clone();
    }
    if is_cloud_device(device_id, "") {
        "Cloud".into()
    } else {
        device_id.to_owned()
    }
}

fn parse_harness_slug(slug: &str) -> Option<HarnessId> {
    HarnessId::from_slug(slug).or_else(|| HarnessId::from_peer_slug(slug))
}

pub(crate) fn refuse_cloud_peer(method: &str) -> Result<(), RpcError> {
    match pacific_rpc::caller() {
        pacific_rpc::Caller::Peer { device: None } => Err(RpcError::Failed(format!(
            "{method}: unverified peer caller cannot invoke host handoff operations."
        ))),
        pacific_rpc::Caller::Peer { device: Some(ref d) }
            if d.starts_with(pacific_proto::CLOUD_DEVICE_PREFIX) =>
        {
            Err(RpcError::Failed(format!(
                "{method}: Cloud machines cannot invoke host handoff operations on another host."
            )))
        }
        _ => Ok(()),
    }
}

fn validate_peer_target_cwd(
    target_cwd: &str,
    local_spaces: &[pacific_proto::Space],
    local_device_id: &str,
    worktrees_root: &Path,
    extra_roots: &[PathBuf],
) -> Result<PathBuf, RpcError> {
    let raw = PathBuf::from(target_cwd);
    if !raw.is_absolute() {
        return Err(RpcError::BadParams(
            "targetCwd must be an absolute path".into(),
        ));
    }
    let canon = std::fs::canonicalize(&raw).map_err(|_| {
        RpcError::Failed("targetCwd does not exist on this device".into())
    })?;
    let in_space = local_spaces.iter().any(|s| {
        s.device_id == local_device_id
            && std::fs::canonicalize(&s.path)
                .is_ok_and(|sp| canon == sp || canon.starts_with(&sp))
    });
    let in_worktrees = std::fs::canonicalize(worktrees_root)
        .is_ok_and(|wt| canon == wt || canon.starts_with(&wt));
    let in_extra = extra_roots.iter().any(|root| {
        std::fs::canonicalize(root).is_ok_and(|r| canon == r || canon.starts_with(&r))
    });
    if !in_space && !in_worktrees && !in_extra {
        return Err(RpcError::Failed(
            "targetCwd must lie inside a registered local project or worktrees directory".into(),
        ));
    }
    Ok(canon)
}

fn strip_url_userinfo(raw: &str) -> String {
    if let Ok(mut parsed) = reqwest::Url::parse(raw) {
        let is_http = matches!(parsed.scheme(), "http" | "https");
        if is_http || parsed.password().is_some() {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            return parsed.to_string();
        }
    }
    raw.to_owned()
}

fn is_non_retryable_apply_error(err: &RpcError) -> bool {
    match err {
        RpcError::BadParams(_) => true,
        RpcError::Failed(msg) => {
            let lower = msg.to_ascii_lowercase();
            lower.contains("sha-256 mismatch")
                || lower.contains("shamismatch")
                || lower.contains("unsafe archive path")
                || lower.contains("unsafearchivepath")
                || lower.contains("exceeds maximum size")
                || lower.contains("bundletoolarge")
                || lower.contains("invalid manifest")
                || lower.contains("invalid branch name")
                || lower.contains("unsupported handoff manifest")
                || lower.contains("could not apply handoff bundle")
                || lower.contains("git apply")
                || lower.contains("git fetch bundle")
                || lower.contains("targetcwd")
                || lower.contains("must lie inside")
                || lower.contains("unverified peer")
                || lower.contains("cloud machines cannot")
                || lower.contains("no local checkout")
                || lower.contains("expectedsha256")
                || lower.contains("stale handoff epoch")
                || lower.contains("host_epoch")
                || lower.contains("not a git repository")
                || lower.contains("repoinprogress")
                || lower.contains("in-progress")
        }
        _ => false,
    }
}

async fn resolve_origin_clone_url(cwd: Option<&Path>, fallback_repo: &str) -> String {
    if let Some(dir) = cwd {
        if let Ok(out) = tokio::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["remote", "get-url", "origin"])
            .kill_on_drop(true)
            .output()
            .await
            && out.status.success()
        {
            let url = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if !url.is_empty() {
                return strip_url_userinfo(&url);
            }
        }
    }
    format!("https://github.com/{fallback_repo}.git")
}

impl EngineRpc {
    fn resolve_local_handoff_dir(
        &self,
        chat: &pacific_proto::Thread,
        target_cwd: Option<&str>,
        target_space_id: Option<&str>,
    ) -> Result<PathBuf, RpcError> {
        let local = self.workspace.device_id();
        let spaces = self.workspace.read_spaces().map_err(failed)?;
        let worktrees_root = PathBuf::from(self.repos.worktree_settings().effective_directory);
        if let Some(cwd) = target_cwd.filter(|s| !s.trim().is_empty()) {
            if matches!(pacific_rpc::caller(), pacific_rpc::Caller::Peer { .. }) {
                let mut extra_roots = Vec::new();
                if crate::runner::is_cloud_platform()
                    && let Some(path) = crate::runner::session().and_then(|s| s.path.as_deref())
                {
                    extra_roots.push(PathBuf::from(path));
                }
                return validate_peer_target_cwd(
                    cwd,
                    &spaces,
                    local,
                    &worktrees_root,
                    &extra_roots,
                );
            }
            return Ok(PathBuf::from(cwd));
        }
        if let Some(space_id) = target_space_id.or(chat.space_id.as_deref()) {
            if let Some(space) = spaces.iter().find(|s| s.id == space_id && s.device_id == local) {
                return Ok(PathBuf::from(&space.path));
            }
            if let Some(origin) = spaces.iter().find(|s| s.id == space_id) {
                if let Some(repo_id) = origin.repository_id.as_deref()
                    && let Some(local_space) = spaces.iter().find(|s| {
                        s.device_id == local && s.repository_id.as_deref() == Some(repo_id)
                    })
                {
                    return Ok(PathBuf::from(&local_space.path));
                }
                if let Some(gh) = origin.github_repo.as_deref()
                    && let Some(local_space) = spaces.iter().find(|s| {
                        s.device_id == local
                            && s.github_repo
                                .as_deref()
                                .is_some_and(|r| r.eq_ignore_ascii_case(gh))
                    })
                {
                    return Ok(PathBuf::from(&local_space.path));
                }
            }
        }
        if crate::runner::is_cloud_platform()
            && let Some(path) = crate::runner::session().and_then(|s| s.path.clone())
        {
            return Ok(PathBuf::from(path));
        }
        if let Some(cwd) = chat.cwd.as_deref().filter(|s| !s.is_empty())
            && Path::new(cwd).exists()
        {
            return Ok(PathBuf::from(cwd));
        }
        Err(RpcError::Failed(
            "No local checkout found for this project — choose a local folder or clone the repository first.".into(),
        ))
    }

    pub(super) async fn prepare_handoff_bundle(
        &self,
        params: serde_json::Value,
    ) -> Result<RpcReply, RpcError> {
        refuse_cloud_peer(methods::PREPARE_HANDOFF_BUNDLE)?;
        let p: PrepareHandoffParams = parse_params(params)?;
        let (sha256, manifest, quiesce_gen) = self
            .prepare_handoff_bundle_inner(&p.chat_id, p.epoch, p.stop_active_turn)
            .await?;
        RpcReply::value(&serde_json::json!({
            "sha256": sha256,
            "manifest": manifest,
            "quiesceGen": quiesce_gen,
        }))
    }

    async fn prepare_handoff_bundle_inner(
        &self,
        chat_id: &str,
        epoch: u64,
        stop_active_turn: bool,
    ) -> Result<(String, handoff::HandoffManifest, u64), RpcError> {
        let chat = self
            .workspace
            .thread(chat_id)
            .map_err(failed)?
            .ok_or_else(|| RpcError::Failed(format!("Chat not found: {chat_id}")))?;
        let local_id = self.workspace.device_id();
        if chat.device_id != local_id {
            return Err(RpcError::Failed(format!(
                "Chat {chat_id} is hosted on {}, not {local_id}",
                chat.device_id
            )));
        }
        if self.sessions.turn_in_flight(chat_id) {
            if !stop_active_turn {
                return Err(RpcError::Failed(
                    "A turn is currently running — stop it first or pass stopActiveTurn: true.".into(),
                ));
            }
            let _ = self.sessions.interrupt(chat_id).await;
            let deadline = tokio::time::Instant::now() + TURN_STOP_TIMEOUT;
            while self.sessions.turn_in_flight(chat_id) {
                if tokio::time::Instant::now() >= deadline {
                    return Err(RpcError::Failed(
                        "Timed out waiting for the active turn to stop.".into(),
                    ));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        let quiesce_gen = self
            .doc_host
            .quiesce_chat_with_gen(chat_id)
            .map_err(RpcError::Failed)?;

        let result: Result<(String, handoff::HandoffManifest), RpcError> = async {
            let cwd = chat
                .cwd
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    crate::runner::session()
                        .and_then(|s| s.path.as_deref())
                        .map(PathBuf::from)
                })
                .ok_or_else(|| RpcError::Failed("Chat has no working directory.".into()))?;
            let data_dir = self.repos.data_dir().to_path_buf();
            let native_req = native_export_request(&chat, &cwd, &data_dir);
            let built = tokio::task::spawn_blocking(move || {
                handoff::build_handoff_bundle(&cwd, native_req.as_ref())
            })
            .await
            .map_err(|e| RpcError::Failed(format!("handoff task panicked: {e}")))?
            .map_err(|e| RpcError::Failed(format!("Could not build handoff bundle: {e}")))?;

            self.cloud()
                .put_handoff_bundle(
                    chat_id,
                    epoch,
                    built.bundle_bytes,
                    &built.sha256_hex,
                )
                .await
                .map_err(failed)?;
            Ok((built.sha256_hex, built.manifest))
        }
        .await;

        match result {
            Ok((sha256, manifest)) => Ok((sha256, manifest, quiesce_gen)),
            Err(err) => {
                self.doc_host.lift_chat_quiesce_gen(chat_id, quiesce_gen);
                Err(err)
            }
        }
    }

    pub(super) async fn apply_handoff_bundle(
        &self,
        params: serde_json::Value,
    ) -> Result<RpcReply, RpcError> {
        refuse_cloud_peer(methods::APPLY_HANDOFF_BUNDLE)?;
        let p: ApplyHandoffParams = parse_params(params)?;
        let expected_sha = p
            .expected_sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                RpcError::BadParams("expectedSha256 is required for applyHandoffBundle".into())
            })?;
        let summary = self
            .apply_handoff_bundle_inner(
                &p.chat_id,
                p.epoch,
                p.target_cwd.as_deref(),
                p.target_space_id.as_deref(),
                Some(expected_sha),
            )
            .await?;
        RpcReply::value(&summary)
    }

    async fn apply_handoff_bundle_inner(
        &self,
        chat_id: &str,
        epoch: u64,
        target_cwd: Option<&str>,
        target_space_id: Option<&str>,
        expected_sha256: Option<&str>,
    ) -> Result<AppliedHandoffSummary, RpcError> {
        let data_dir = self.repos.data_dir().to_path_buf();
        let apply_mutex = handoff_apply_lock(chat_id, epoch);
        let _guard = apply_mutex.lock().await;
        if let Some(cached) = read_handoff_applied_marker(&data_dir, chat_id, epoch)
            && marker_sha_matches(cached.sha256.as_deref(), expected_sha256)
        {
            self.doc_host.lift_chat_quiesce(chat_id);
            return Ok(cached);
        }
        let chat = self
            .workspace
            .thread(chat_id)
            .map_err(failed)?
            .ok_or_else(|| RpcError::Failed(format!("Chat not found: {chat_id}")))?;
        if epoch <= chat.host_epoch {
            return Err(RpcError::Failed(format!(
                "Stale handoff epoch {epoch} (current host_epoch is {})",
                chat.host_epoch
            )));
        }
        let target_dir = self.resolve_local_handoff_dir(&chat, target_cwd, target_space_id)?;
        let worktrees_root = PathBuf::from(self.repos.worktree_settings().effective_directory);
        let (bundle_bytes, header_sha) = self
            .cloud()
            .get_handoff_bundle(chat_id, epoch)
            .await
            .map_err(failed)?;
        let expected_sha = expected_sha256.map(str::to_owned).or(header_sha);
        let roots = default_native_session_roots(&data_dir);
        let chat_id_owned = chat_id.to_owned();
        let expected_sha_for_apply = expected_sha.clone();
        let applied = tokio::task::spawn_blocking(move || {
            handoff::apply_handoff_bundle(
                &bundle_bytes,
                expected_sha_for_apply.as_deref(),
                &target_dir,
                &worktrees_root,
                &chat_id_owned,
                &roots,
            )
        })
        .await
        .map_err(|e| RpcError::Failed(format!("handoff apply task panicked: {e}")))?
        .map_err(|e| RpcError::Failed(format!("Could not apply handoff bundle: {e}")))?;

        // Write the applied marker immediately before running `.agents/resume` so a
        // concurrent boot path or retry never re-downloads or double-applies this epoch.
        write_handoff_applied_marker(&data_dir, chat_id, epoch, &applied, expected_sha.as_deref());
        // Lift any prior per-chat quiesce so Cloud→Local→Cloud within 180s never leaves
        // this host quiesced after a successful apply.
        self.doc_host.lift_chat_quiesce(chat_id);
        if crate::runner::is_cloud_platform() {
            let _ = crate::cloud_hooks::run_resume(
                &applied.cwd,
                &data_dir,
                crate::cloud_hooks::ResumeOpts {
                    chat_id: Some(chat_id.to_owned()),
                    wake_kind: crate::cloud_hooks::WakeKind::Initial,
                    ..crate::cloud_hooks::ResumeOpts::default()
                },
            )
            .await;
        }
        Ok(AppliedHandoffSummary::from_applied(
            &applied,
            expected_sha.as_deref(),
        ))
    }

    pub(super) async fn abort_handoff_quiesce(
        &self,
        params: serde_json::Value,
    ) -> Result<RpcReply, RpcError> {
        refuse_cloud_peer(methods::ABORT_HANDOFF_QUIESCE)?;
        let p: AbortQuiesceParams = parse_params(params)?;
        if let Some(quiesce_gen) = p.quiesce_gen {
            self.doc_host
                .lift_chat_quiesce_gen(&p.chat_id, quiesce_gen);
        } else {
            self.doc_host.lift_chat_quiesce(&p.chat_id);
        }
        RpcReply::value(&serde_json::json!({ "ok": true }))
    }

    async fn wait_and_apply_on_target(
        &self,
        target_device_id: &str,
        chat_id: &str,
        epoch: u64,
        expected_sha256: &str,
        target_cwd: Option<&str>,
        target_space_id: Option<&str>,
    ) -> Result<AppliedHandoffSummary, RpcError> {
        let deadline = tokio::time::Instant::now() + TARGET_ONLINE_TIMEOUT;
        let apply_params = serde_json::json!({
            "chatId": chat_id,
            "epoch": epoch,
            "expectedSha256": expected_sha256,
            "targetCwd": target_cwd,
            "targetSpaceId": target_space_id,
        });
        let mut last_err: Option<RpcError>;
        loop {
            match self
                .forward(target_device_id, methods::APPLY_HANDOFF_BUNDLE, apply_params.clone())
                .await
            {
                Ok(RpcReply::Value(value)) => {
                    return serde_json::from_value(value).map_err(|e| {
                        RpcError::Failed(format!("Unexpected apply handoff response: {e}"))
                    });
                }
                Ok(_) => {
                    return Err(RpcError::Failed(
                        "Unexpected streaming reply from apply handoff".into(),
                    ));
                }
                Err(err) => {
                    if is_non_retryable_apply_error(&err) {
                        return Err(err);
                    }
                    last_err = Some(err);
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(last_err.unwrap_or_else(|| {
                    RpcError::Failed(format!(
                        "Timed out waiting for target machine {target_device_id} to come online."
                    ))
                }));
            }
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
    }

    pub(super) async fn move_chat_host(
        &self,
        params: serde_json::Value,
    ) -> Result<RpcReply, RpcError> {
        if crate::runner::is_cloud_platform() {
            return Err(RpcError::Failed(
                "MoveChatHost cannot run inside a Cloud sandbox; initiate moves from a desktop or mobile client.".into(),
            ));
        }
        refuse_cloud_peer(methods::MOVE_CHAT_HOST)?;
        let p: MoveChatHostParams = parse_params(params)?;
        let move_mutex = move_chat_lock(&p.chat_id);
        let _move_guard = move_mutex.lock().await;
        let chat = self
            .workspace
            .thread(&p.chat_id)
            .map_err(failed)?
            .ok_or_else(|| RpcError::Failed(format!("Chat not found: {}", p.chat_id)))?;
        let local_id = self.workspace.device_id().to_owned();
        let from_device_id = chat.device_id.clone();
        let expected_epoch = chat.host_epoch;
        let next_epoch = expected_epoch + 1;
        let target_is_cloud = p.target == "cloud";
        let from_is_cloud = is_cloud_device(&from_device_id, "");
        let cloud = self.cloud();
        if !cloud.is_available() {
            return Err(RpcError::Failed(crate::cloud_client::UNAVAILABLE.into()));
        }

        if target_is_cloud {
            if from_device_id != local_id {
                return Err(RpcError::Failed(
                    "Move to Cloud must be initiated from the machine currently hosting the chat."
                        .into(),
                ));
            }
            let (sha256, manifest, quiesce_gen) = self
                .prepare_handoff_bundle_inner(&p.chat_id, next_epoch, p.stop_active_turn)
                .await?;
            let space_id = p.target_space_id.clone().or_else(|| chat.space_id.clone());
            let repo_name = space_id
                .as_deref()
                .and_then(|sid| self.workspace.space(sid).ok().flatten())
                .and_then(|s| s.github_repo);
            let mut attach_body = serde_json::json!({
                "handoffEpoch": next_epoch,
            });
            let branch_str = manifest
                .branch
                .as_deref()
                .or(chat.branch.as_deref())
                .unwrap_or("main");
            if let Some(repo) = repo_name {
                let clone_url =
                    resolve_origin_clone_url(chat.cwd.as_deref().map(Path::new), &repo).await;
                attach_body["repo"] = serde_json::json!({
                    "fullName": repo,
                    "cloneUrl": clone_url,
                    "defaultBranch": branch_str,
                });
            }
            if let Some(branch) = manifest.branch.as_deref().or(chat.branch.as_deref()) {
                attach_body["branch"] = serde_json::Value::String(branch.to_owned());
            }
            if let Some(machine) = p.machine.as_deref() {
                attach_body["machine"] = serde_json::Value::String(machine.to_owned());
            }
            if let Some(reach) = p.reach {
                attach_body["reach"] = serde_json::Value::String(reach.as_str().to_owned());
            }
            if let Some(sid) = space_id.as_deref() {
                attach_body["spaceId"] = serde_json::Value::String(sid.to_owned());
            }

            let attached = match cloud.attach_cloud_session(&p.chat_id, attach_body).await {
                Ok(res) => res,
                Err(err) => {
                    let cloud_cleanup = cloud.clone();
                    let chat_cleanup = p.chat_id.clone();
                    tokio::spawn(async move {
                        let _ = cloud_cleanup
                            .delete_handoff_bundle(&chat_cleanup, next_epoch)
                            .await;
                    });
                    self.doc_host.lift_chat_quiesce_gen(&p.chat_id, quiesce_gen);
                    return Err(failed(err));
                }
            };
            let to_device_id = attached.session.device_id.clone();

            let applied = match self
                .wait_and_apply_on_target(
                    &to_device_id,
                    &p.chat_id,
                    next_epoch,
                    &sha256,
                    p.target_cwd.as_deref().or(attached.session.path.as_deref()),
                    space_id.as_deref(),
                )
                .await
            {
                Ok(applied) => applied,
                Err(err) => {
                    let cloud_detach = cloud.clone();
                    let chat_detach = p.chat_id.clone();
                    tokio::spawn(async move {
                        let _ = cloud_detach
                            .delete_handoff_bundle(&chat_detach, next_epoch)
                            .await;
                        let _ = cloud_detach.detach_cloud_session(&chat_detach, false).await;
                    });
                    self.doc_host.lift_chat_quiesce_gen(&p.chat_id, quiesce_gen);
                    return Err(err);
                }
            };

            let move_body = serde_json::json!({
                "chatId": p.chat_id,
                "fromDeviceId": from_device_id,
                "toDeviceId": to_device_id,
                "expectedEpoch": expected_epoch,
                "cwd": applied.cwd,
                "branch": applied.branch,
                "dormantCloudDeviceId": serde_json::Value::Null,
            });
            let move_res = match cloud.move_chat_host_detailed(move_body).await {
                Ok(res) => res,
                Err(err) => {
                    if err.is_definitive_pre_commit_rejection() {
                        let cloud_detach = cloud.clone();
                        let chat_detach = p.chat_id.clone();
                        tokio::spawn(async move {
                            let _ = cloud_detach
                                .delete_handoff_bundle(&chat_detach, next_epoch)
                                .await;
                            let _ = cloud_detach.detach_cloud_session(&chat_detach, false).await;
                        });
                        self.doc_host.lift_chat_quiesce_gen(&p.chat_id, quiesce_gen);
                    } else {
                        let current = self.workspace.thread(&p.chat_id).ok().flatten();
                        let transferred = current.as_ref().is_some_and(|c| {
                            c.host_epoch > expected_epoch || c.device_id == to_device_id
                        });
                        tracing::warn!(
                            chat = %p.chat_id,
                            epoch_conflict = err.is_epoch_conflict(),
                            transferred,
                            "move_chat_host did not confirm cleanly; skipping detach/bundle delete/unquiesce"
                        );
                    }
                    return Err(failed(err.into_engine_error()));
                }
            };
            let confirmed_epoch = move_res
                .get("hostEpoch")
                .and_then(|v| v.as_u64())
                .unwrap_or(next_epoch);

            self.workspace
                .set_chat_host_moved(
                    &p.chat_id,
                    &to_device_id,
                    Some(&applied.cwd),
                    applied.branch.as_deref(),
                    confirmed_epoch,
                    None,
                )
                .map_err(failed)?;

            let meta = HostHandoffMeta {
                from_device_id: from_device_id.clone(),
                to_device_id: to_device_id.clone(),
                host_epoch: confirmed_epoch,
                branch: applied.branch.clone(),
                cwd: Some(applied.cwd.clone()),
                unpushed_commits: applied.unpushed_commits,
                changed_files: applied.changed_files,
                skipped_files: applied.skipped_files.clone(),
                native_session_transferred: applied.native_session_transferred,
            };
            if let Ok(handle) = self.doc_host.open(&p.chat_id) {
                let from_label = device_label(&self.workspace, &from_device_id);
                let to_label = device_label(&self.workspace, &to_device_id);
                let _ = handle.write_machine_switch(
                    &from_label,
                    &to_label,
                    &meta,
                    crate::now_ms(),
                );
                self.doc_host.flush_all();
            }
            if applied.native_session_transferred
                && let Some(sid) = applied.native_session_id.as_deref()
                && let Some(harness) = applied
                    .manifest
                    .harness_session
                    .as_ref()
                    .and_then(|h| parse_harness_slug(&h.harness))
            {
                self.sessions
                    .record_transferred_harness_session(&p.chat_id, sid, &applied.cwd, harness);
            } else {
                self.sessions.forget_harness_session(&p.chat_id);
            }

            let cloud_cleanup = cloud.clone();
            let chat_id_cleanup = p.chat_id.clone();
            tokio::spawn(async move {
                let _ = cloud_cleanup
                    .delete_handoff_bundle(&chat_id_cleanup, next_epoch)
                    .await;
            });

            return RpcReply::value(&MoveChatHostResult {
                chat_id: p.chat_id,
                from_device_id,
                to_device_id,
                host_epoch: confirmed_epoch,
                cwd: Some(applied.cwd),
                branch: applied.branch,
                unpushed_commits: applied.unpushed_commits,
                changed_files: applied.changed_files,
                skipped_files: applied.skipped_files,
                created_worktree: applied.created_worktree,
                native_session_transferred: applied.native_session_transferred,
            });
        }

        // Cloud → Local (or Device A → Local)
        let to_device_id = if p.target == "local" || p.target == local_id {
            local_id.clone()
        } else {
            p.target.clone()
        };
        if to_device_id != local_id {
            return self.forward(&to_device_id, methods::MOVE_CHAT_HOST, serde_json::to_value(&p).unwrap_or_default()).await;
        }
        if from_device_id == local_id {
            return Err(RpcError::Failed("Chat is already hosted on this device.".into()));
        }

        // Best-effort clear any stale/poisoned bundle slot at next_epoch before uploading.
        let _ = cloud.delete_handoff_bundle(&p.chat_id, next_epoch).await;

        let prep_reply = self
            .forward(
                &from_device_id,
                methods::PREPARE_HANDOFF_BUNDLE,
                serde_json::json!({
                    "chatId": p.chat_id,
                    "epoch": next_epoch,
                    "stopActiveTurn": p.stop_active_turn,
                }),
            )
            .await?;
        let (sha256, quiesce_gen) = match prep_reply {
            RpcReply::Value(v) => (
                v.get("sha256")
                    .and_then(|s| s.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                v.get("quiesceGen").and_then(|g| g.as_u64()),
            ),
            _ => (None, None),
        };
        let abort_source = || {
            let links = self.links.clone();
            let src = from_device_id.clone();
            let cid = p.chat_id.clone();
            tokio::spawn(async move {
                if let Some(links) = links
                    && let Ok(client) = links.client(&src).await
                {
                    let mut body = serde_json::json!({ "chatId": cid });
                    if let Some(qg) = quiesce_gen {
                        body["quiesceGen"] = serde_json::Value::from(qg);
                    }
                    let _ = client.call(methods::ABORT_HANDOFF_QUIESCE, body).await;
                }
            });
        };
        let Some(sha256) = sha256 else {
            let cloud_cleanup = cloud.clone();
            let chat_cleanup = p.chat_id.clone();
            tokio::spawn(async move {
                let _ = cloud_cleanup
                    .delete_handoff_bundle(&chat_cleanup, next_epoch)
                    .await;
            });
            abort_source();
            return Err(RpcError::Failed(
                "Source host did not return a sha256 digest for the handoff bundle.".into(),
            ));
        };

        let applied = match self
            .apply_handoff_bundle_inner(
                &p.chat_id,
                next_epoch,
                p.target_cwd.as_deref(),
                p.target_space_id.as_deref(),
                Some(&sha256),
            )
            .await
        {
            Ok(applied) => applied,
            Err(err) => {
                let cloud_cleanup = cloud.clone();
                let chat_cleanup = p.chat_id.clone();
                tokio::spawn(async move {
                    let _ = cloud_cleanup
                        .delete_handoff_bundle(&chat_cleanup, next_epoch)
                        .await;
                });
                abort_source();
                return Err(err);
            }
        };

        let dormant_cloud = from_is_cloud.then_some(from_device_id.as_str());
        let move_body = serde_json::json!({
            "chatId": p.chat_id,
            "fromDeviceId": from_device_id,
            "toDeviceId": to_device_id,
            "expectedEpoch": expected_epoch,
            "cwd": applied.cwd,
            "branch": applied.branch,
            "dormantCloudDeviceId": dormant_cloud,
        });
        let move_res = match cloud.move_chat_host_detailed(move_body).await {
            Ok(res) => res,
            Err(err) => {
                if err.is_definitive_pre_commit_rejection() {
                    let cloud_cleanup = cloud.clone();
                    let chat_cleanup = p.chat_id.clone();
                    tokio::spawn(async move {
                        let _ = cloud_cleanup
                            .delete_handoff_bundle(&chat_cleanup, next_epoch)
                            .await;
                    });
                    abort_source();
                } else {
                    let current = self.workspace.thread(&p.chat_id).ok().flatten();
                    let transferred = current.as_ref().is_some_and(|c| {
                        c.host_epoch > expected_epoch || c.device_id == to_device_id
                    });
                    tracing::warn!(
                        chat = %p.chat_id,
                        epoch_conflict = err.is_epoch_conflict(),
                        transferred,
                        "Cloud→Local move_chat_host did not confirm cleanly; skipping bundle delete/abort_source"
                    );
                }
                return Err(failed(err.into_engine_error()));
            }
        };
        let confirmed_epoch = move_res
            .get("hostEpoch")
            .and_then(|v| v.as_u64())
            .unwrap_or(next_epoch);

        if from_is_cloud {
            if let Err(err) = cloud.detach_cloud_session(&p.chat_id, false).await {
                tracing::warn!(chat = %p.chat_id, error = %err, "detach_cloud_session failed after host move");
            }
        }

        self.workspace
            .set_chat_host_moved(
                &p.chat_id,
                &to_device_id,
                Some(&applied.cwd),
                applied.branch.as_deref(),
                confirmed_epoch,
                dormant_cloud,
            )
            .map_err(failed)?;

        let meta = HostHandoffMeta {
            from_device_id: from_device_id.clone(),
            to_device_id: to_device_id.clone(),
            host_epoch: confirmed_epoch,
            branch: applied.branch.clone(),
            cwd: Some(applied.cwd.clone()),
            unpushed_commits: applied.unpushed_commits,
            changed_files: applied.changed_files,
            skipped_files: applied.skipped_files.clone(),
            native_session_transferred: applied.native_session_transferred,
        };
        if let Ok(handle) = self.doc_host.open(&p.chat_id) {
            let from_label = device_label(&self.workspace, &from_device_id);
            let to_label = device_label(&self.workspace, &to_device_id);
            let _ = handle.write_machine_switch(
                &from_label,
                &to_label,
                &meta,
                crate::now_ms(),
            );
            self.doc_host.flush_all();
        }
        if applied.native_session_transferred
            && let Some(sid) = applied.native_session_id.as_deref()
            && let Some(harness) = applied
                .manifest
                .harness_session
                .as_ref()
                .and_then(|h| parse_harness_slug(&h.harness))
        {
            self.sessions
                .record_transferred_harness_session(&p.chat_id, sid, &applied.cwd, harness);
        } else {
            self.sessions.forget_harness_session(&p.chat_id);
        }

        self.doc_host.lift_chat_quiesce(&p.chat_id);

        let cloud_cleanup = cloud.clone();
        let chat_id_cleanup = p.chat_id.clone();
        tokio::spawn(async move {
            let _ = cloud_cleanup
                .delete_handoff_bundle(&chat_id_cleanup, next_epoch)
                .await;
        });

        RpcReply::value(&MoveChatHostResult {
            chat_id: p.chat_id,
            from_device_id,
            to_device_id,
            host_epoch: confirmed_epoch,
            cwd: Some(applied.cwd),
            branch: applied.branch,
            unpushed_commits: applied.unpushed_commits,
            changed_files: applied.changed_files,
            skipped_files: applied.skipped_files,
            created_worktree: applied.created_worktree,
            native_session_transferred: applied.native_session_transferred,
        })
    }

    pub(super) async fn host_preview_port(
        &self,
        params: serde_json::Value,
    ) -> Result<RpcReply, RpcError> {
        let p: HostPreviewPortParams = parse_params(params)?;
        if pacific_preview::cloud_host::is_reserved_boat_port(p.port)
            || (crate::runner::is_cloud_platform() && p.port < 1024)
        {
            return Err(RpcError::BadParams(format!(
                "Port {} cannot be exposed on Cloud.",
                p.port
            )));
        }
        let cloud = self.cloud();
        if cloud.is_available() {
            match cloud
                .host_preview_port_detailed(&p.chat_id, p.port, p.title.as_deref())
                .await
            {
                Ok(res) => return RpcReply::value(&res),
                Err(err)
                    if !crate::runner::is_cloud_platform()
                        || !err.is_unavailable_for_local_fallback() =>
                {
                    return Err(failed(err.into_engine_error()));
                }
                Err(err) => {
                    tracing::warn!(
                        port = p.port,
                        error = %err.into_engine_error(),
                        "edge host-port unavailable; trying local Boat host CLI"
                    );
                }
            }
        }
        if crate::runner::is_cloud_platform()
            && let Some(url) = pacific_preview::cloud_host::try_local_boat_host(p.port).await
        {
            return RpcReply::value(&CloudHostPreviewResult {
                port: p.port,
                url,
                title: p.title,
            });
        }
        Err(RpcError::Failed(
            EngineError::Other("Cloud HTTPS preview hosting is unavailable.".into()).to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pacific_rpc::{Caller, with_caller};

    #[tokio::test]
    async fn refuse_cloud_peer_fails_closed_on_unverified_and_cloud_peers() {
        let err_none = with_caller(Caller::Peer { device: None }, async {
            refuse_cloud_peer(methods::APPLY_HANDOFF_BUNDLE)
        })
        .await;
        assert!(err_none.is_err());

        let err_cloud = with_caller(
            Caller::Peer {
                device: Some(format!("{}abc123", pacific_proto::CLOUD_DEVICE_PREFIX)),
            },
            async { refuse_cloud_peer(methods::APPLY_HANDOFF_BUNDLE) },
        )
        .await;
        assert!(err_cloud.is_err());

        let ok_peer = with_caller(
            Caller::Peer {
                device: Some("mac-verified-1".into()),
            },
            async { refuse_cloud_peer(methods::APPLY_HANDOFF_BUNDLE) },
        )
        .await;
        assert!(ok_peer.is_ok());

        let ok_local = with_caller(Caller::Local, async {
            refuse_cloud_peer(methods::APPLY_HANDOFF_BUNDLE)
        })
        .await;
        assert!(ok_local.is_ok());
    }

    #[test]
    fn validate_peer_target_cwd_restricts_to_registered_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let space_dir = tmp.path().join("proj");
        let wt_dir = tmp.path().join("worktrees");
        let outside_dir = tmp.path().join("outside");
        std::fs::create_dir_all(&space_dir).unwrap();
        std::fs::create_dir_all(&wt_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let spaces = vec![pacific_proto::Space {
            id: "sp1".into(),
            device_id: "mac-1".into(),
            path: space_dir.to_string_lossy().into_owned(),
            name: None,
            git_detected: true,
            git_checked_at: None,
            checkout_id: None,
            repository_id: None,
            github_repo: None,
            icon: None,
            created_at: chrono::Utc::now(),
        }];

        assert!(
            validate_peer_target_cwd(space_dir.to_str().unwrap(), &spaces, "mac-1", &wt_dir, &[])
                .is_ok()
        );
        assert!(
            validate_peer_target_cwd(wt_dir.to_str().unwrap(), &spaces, "mac-1", &wt_dir, &[])
                .is_ok()
        );
        assert!(
            validate_peer_target_cwd(
                outside_dir.to_str().unwrap(),
                &spaces,
                "mac-1",
                &wt_dir,
                &[]
            )
            .is_err()
        );
        assert!(
            validate_peer_target_cwd(
                outside_dir.to_str().unwrap(),
                &spaces,
                "mac-1",
                &wt_dir,
                &[outside_dir.clone()]
            )
            .is_ok()
        );
        assert!(
            validate_peer_target_cwd("relative/path", &spaces, "mac-1", &wt_dir, &[]).is_err()
        );
    }

    #[test]
    fn strip_url_userinfo_and_marker_sha_match_behave_safely() {
        assert_eq!(
            strip_url_userinfo("https://user:secret@github.com/org/repo.git"),
            "https://github.com/org/repo.git"
        );
        assert_eq!(
            strip_url_userinfo("git@github.com:org/repo.git"),
            "git@github.com:org/repo.git"
        );
        assert_eq!(
            strip_url_userinfo("ssh://token:pass@github.com/org/repo.git"),
            "ssh://github.com/org/repo.git"
        );

        assert!(marker_sha_matches(Some("abc123"), Some("ABC123")));
        assert!(!marker_sha_matches(Some("abc123"), Some("def456")));
        assert!(!marker_sha_matches(None, Some("abc123")));
        assert!(!marker_sha_matches(Some("abc123"), None));
    }

    #[test]
    fn non_retryable_apply_errors_are_classified() {
        assert!(is_non_retryable_apply_error(&RpcError::BadParams("missing".into())));
        assert!(is_non_retryable_apply_error(&RpcError::Failed(
            "Could not apply handoff bundle: handoff bundle SHA-256 mismatch".into()
        )));
        assert!(is_non_retryable_apply_error(&RpcError::Failed(
            "unsafe archive path: ../evil".into()
        )));
        assert!(is_non_retryable_apply_error(&RpcError::Failed(
            "Stale handoff epoch 1 (current host_epoch is 2)".into()
        )));
        assert!(!is_non_retryable_apply_error(&RpcError::Failed(
            "peer offline".into()
        )));
        assert!(!is_non_retryable_apply_error(&RpcError::Failed(
            "Chat not found: c1".into()
        )));
    }
}
