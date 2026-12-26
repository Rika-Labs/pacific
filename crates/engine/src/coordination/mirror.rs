//! Keep the original Markdown files and registry rows. A private sidecar
//! records both the last acknowledged revision and any outstanding write.
//! A retry replays the very same body, even across a restart or folder rename.
use std::{io::Write, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::time::timeout;

use super::*;
use crate::{
    Uploads,
    drive::{self, Error},
};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Entry {
    id: String,
    path: String,
    rev: Value,
}

#[derive(Clone, Serialize, Deserialize)]
struct Pending {
    path: String,
    title: String,
    text: String,
    request_id: String,
    #[serde(default)]
    conflict: bool,
}

#[derive(Default, Serialize, Deserialize)]
struct Mirror {
    remote: Option<Entry>,
    pending: Option<Pending>,
}

fn atomic(path: &Path, bytes: &[u8]) -> Result<(), EngineError> {
    let folder = path
        .parent()
        .ok_or_else(|| invalid("no folder for artifacts"))?;
    std::fs::create_dir_all(folder)?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| EngineError::Io(e.error))?;
    Ok(())
}

impl Mirror {
    fn load(path: &Path) -> Result<Option<Self>, EngineError> {
        let sidecar = path.with_extension("drive.json");
        if sidecar.is_symlink() {
            return Err(invalid("invalid Drive state path"));
        }
        match std::fs::read(sidecar) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|_| invalid("invalid Drive state")),
        }
    }

    fn persist(&self, path: &Path) -> Result<(), EngineError> {
        let bytes = serde_json::to_vec(self).map_err(|_| invalid("couldn't encode Drive state"))?;
        atomic(&path.with_extension("drive.json"), &bytes)
    }
}

fn entry(value: Value) -> Result<Entry, Error> {
    serde_json::from_value::<Entry>(value)
        .ok()
        .filter(|e| !e.id.is_empty() && !e.path.is_empty() && !e.rev.is_null())
        .ok_or_else(|| Error::Other("invalid file entry".into()))
}

fn markdown(data: &Value) -> Option<String> {
    match data["text"].as_str() {
        Some(text) => Some(text.to_owned()),
        None => String::from_utf8(STANDARD.decode(data["base64"].as_str()?).ok()?).ok(),
    }
}

fn status(remote: &Entry) -> Value {
    json!({"status":"synced", "id":remote.id, "path":remote.path, "rev":remote.rev,
           "url":format!("pacific://open/drive/{}",remote.id)})
}

impl Artifacts {
    pub(super) fn store(
        &self,
        ws: &WorkspaceHost,
        owner: &Thread,
        artifact: &ThreadArtifact,
        path: &Path,
        text: &str,
        rev: Option<Value>,
    ) -> Result<(), EngineError> {
        if ws.edge_expected() {
            let mut state = Mirror::load(path)?.unwrap_or_default();
            if let Some(rev) = rev {
                let remote = state.remote.as_mut().ok_or_else(|| {
                    invalid("read this artifact before supplying a Drive revision")
                })?;
                if !rev.is_string() && !rev.is_u64() {
                    return Err(invalid("invalid Drive revision"));
                }
                remote.rev = rev;
            }
            let target = state
                .remote
                .as_ref()
                .map(|r| r.path.clone())
                .or_else(|| state.pending.as_ref().map(|p| p.path.clone()))
                .unwrap_or_else(|| drive::artifact_path(ws, owner, artifact));
            state.pending = Some(Pending {
                path: target,
                title: artifact.title.clone(),
                text: text.to_owned(),
                request_id: crate::new_id(),
                conflict: false,
            });
            state.persist(path)?;
        }
        atomic(path, text.as_bytes())
    }

    // Only look inside account-owned upload roots, including roots explicitly
    // granted by local import. Never follow a link to an unrelated file.
    fn legacy(&self, uploads: &Uploads, thread: &str, id: &str) -> Option<String> {
        std::iter::once(uploads.dir().to_owned())
            .chain(uploads.read_only_roots())
            .find_map(|dir| {
                let files = Artifacts::new(&dir);
                let path = files.file(thread, id).ok()?;
                if path.is_symlink()
                    || path.metadata().ok()?.len() > pacific_proto::THREAD_ARTIFACT_MAX_BYTES as u64
                {
                    return None;
                }
                std::fs::read_to_string(path).ok()
            })
    }

    fn stage(
        &self,
        ws: &WorkspaceHost,
        uploads: &Uploads,
        thread: &str,
        id: &str,
    ) -> Result<Option<Mirror>, EngineError> {
        let _guard = ws.drive().lock_local();
        let path = self.file(thread, id)?;
        if let Some(state) = Mirror::load(&path)? {
            return Ok(Some(state));
        }
        let Some(text) = self.legacy(uploads, thread, id) else {
            return Ok(None);
        };
        let Some(owner) = ws.thread(thread)? else {
            return Ok(None);
        };
        let Some(a) = owner.artifacts.iter().find(|a| a.id == id) else {
            return Ok(None);
        };
        if ws.artifact_drive_id(thread, id).is_some() {
            return Ok(None);
        }
        // The same legacy file can arrive from more than one device. Even
        // without a local acknowledgement, the same import has one identity.
        let key = Sha256::new()
            .chain_update(thread)
            .chain_update([0])
            .chain_update(id)
            .chain_update([0])
            .chain_update(&text)
            .finalize();
        let pending = Pending {
            path: drive::artifact_path(ws, &owner, a),
            title: a.title.clone(),
            text,
            request_id: format!("{key:x}"),
            conflict: false,
        };
        if !path.is_file() {
            atomic(&path, pending.text.as_bytes())?;
        }
        let state = Mirror {
            remote: None,
            pending: Some(pending),
        };
        state.persist(&path)?;
        Ok(Some(state))
    }

    async fn sync_one(
        &self,
        ws: &WorkspaceHost,
        uploads: &Uploads,
        thread: &str,
        id: &str,
    ) -> anyhow::Result<Value> {
        let _transfer = ws.drive().transfer.lock().await;
        let (files, workspace, roots, owner, artifact) = (
            self.clone(),
            ws.clone(),
            uploads.clone(),
            thread.to_owned(),
            id.to_owned(),
        );
        let Some(mut state) =
            tokio::task::spawn_blocking(move || files.stage(&workspace, &roots, &owner, &artifact))
                .await??
        else {
            return Ok(Value::Null);
        };
        let Some(pending) = &state.pending else {
            if let Some(remote) = &state.remote {
                if ws.artifact_drive_id(thread, id).is_none() {
                    ws.link_artifact(thread, id, &remote.id)?;
                }
                return Ok(status(remote));
            }
            return Ok(Value::Null);
        };
        let path = self.file(thread, id)?;
        // Pin the revision on the first write after changing hosts. A retry
        // must not silently advance to a newer revision edited elsewhere.
        if state.remote.is_none()
            && let Some(file) = ws.artifact_drive_id(thread, id)
        {
            let current = entry(ws.drive().post(ws, "read", &json!({"id":file})).await?)?;
            let _guard = ws.drive().lock_local();
            let Some(mut latest) = Mirror::load(&path)? else {
                return Ok(Value::Null);
            };
            if latest
                .pending
                .as_ref()
                .is_none_or(|p| p.request_id != pending.request_id)
            {
                return Ok(json!({"status":"pending"}));
            }
            latest.remote = Some(current.clone());
            latest.persist(&path)?;
            state.remote = Some(current);
        }
        let target = state
            .remote
            .as_ref()
            .map(|r| &r.path)
            .unwrap_or(&pending.path);
        let conflict = || json!({"status":"conflict","httpStatus":409,"path":target,"id":state.remote.as_ref().map(|r|&r.id)});
        if pending.conflict {
            return Ok(conflict());
        }
        let mut body = json!({"threadId":thread,"artifactId":id,"title":pending.title,"path":target,
                              "text":pending.text,"mime":"text/markdown","requestId":pending.request_id});
        if let Some(remote) = &state.remote {
            body["rev"] = remote.rev.clone();
        }
        let result = ws.drive().post(ws, "write", &body).await.and_then(entry);
        // A second save or thread deletion can finish during the HTTP request.
        let _guard = ws.drive().lock_local();
        let Some(mut latest) = Mirror::load(&path)? else {
            return Ok(Value::Null);
        };
        let same = latest
            .pending
            .as_ref()
            .is_some_and(|p| p.request_id == pending.request_id);
        match result {
            Ok(remote) => {
                if same {
                    latest.pending = None;
                }
                if let Some(newer) = &mut latest.pending {
                    newer.path.clone_from(&remote.path);
                }
                latest.remote = Some(remote.clone());
                latest.persist(&path)?;
                ws.link_artifact(thread, id, &remote.id)?;
                Ok(status(&remote))
            }
            Err(Error::Http(409, _)) => {
                if same && let Some(p) = &mut latest.pending {
                    p.conflict = true;
                    latest.persist(&path)?;
                }
                Ok(conflict())
            }
            Err(err) => Err(err.into()),
        }
    }

    pub(crate) async fn publish(
        &self,
        ws: &WorkspaceHost,
        uploads: &Uploads,
        thread: &str,
        id: &str,
    ) -> Value {
        if !ws.edge_expected() {
            return json!({"status":"local"});
        }
        match timeout(
            Duration::from_secs(4),
            self.sync_one(ws, uploads, thread, id),
        )
        .await
        {
            Ok(Ok(value)) => value,
            Ok(Err(err)) => json!({"status":"pending","error":err.to_string()}),
            Err(_) => json!({"status":"pending"}),
        }
    }

    pub(crate) async fn read_synced(
        &self,
        ws: &WorkspaceHost,
        uploads: &Uploads,
        thread: &str,
        id: &str,
    ) -> Result<ArtifactText, EngineError> {
        let path = self.file(thread, id)?;
        let owner = ws
            .thread(thread)?
            .ok_or_else(|| invalid("no such thread"))?;
        let artifact = owner
            .artifacts
            .iter()
            .find(|a| a.id == id)
            .cloned()
            .ok_or_else(|| invalid("that artifact is gone"))?;
        let read = |text, drive| ArtifactText {
            artifact: artifact.clone(),
            thread_id: thread.into(),
            text,
            drive,
        };
        if !ws.edge_expected() {
            return self.read(ws, thread, id);
        }
        let state = Mirror::load(&path)?.unwrap_or_default();
        if let Some(p) = state.pending {
            let mut info = if p.conflict {
                json!({"status":"conflict","httpStatus":409,"path":p.path})
            } else {
                json!({"status":"pending","path":p.path})
            };
            if let Some(remote) = state.remote {
                info["path"] = json!(remote.path);
                info["id"] = json!(remote.id);
                info["url"] = json!(format!("pacific://open/drive/{}", remote.id));
            }
            return Ok(read(p.text, Some(info)));
        }
        let file = ws
            .artifact_drive_id(thread, id)
            .or_else(|| state.remote.as_ref().map(|r| r.id.clone()));
        // A fresh peer can see the overview before the separate file link
        // arrives. Its initial path is deterministic until the first rename.
        if file.is_some() || !path.is_file() {
            let body = file
                .map(|id| json!({"id":id}))
                .unwrap_or_else(|| json!({"path":drive::artifact_path(ws, &owner, &artifact)}));
            let fetch = ws.drive().post(ws, "read", &body);
            if let Ok(Ok(data)) = timeout(Duration::from_secs(6), fetch).await
                && let Some(text) = markdown(&data)
                && let Ok(remote) = entry(data)
            {
                let _guard = ws.drive().lock_local();
                let current = Mirror::load(&path)?.unwrap_or_default();
                if let Some(p) = current.pending {
                    return Ok(read(
                        p.text,
                        Some(json!({"status":"pending","path":p.path})),
                    ));
                }
                let info = status(&remote);
                // Never replace a newer local save with a late read response.
                if current.remote == state.remote && ws.thread(thread)?.is_some() {
                    atomic(&path, text.as_bytes())?;
                    Mirror {
                        remote: Some(remote),
                        pending: None,
                    }
                    .persist(&path)?;
                }
                return Ok(read(text, Some(info)));
            }
        }
        self.legacy(uploads, thread, id)
            .map(|text| {
                read(
                    text,
                    state.remote.as_ref().map(|r| {
                        let mut info = status(r);
                        info["status"] = json!("cached");
                        info
                    }),
                )
            })
            .ok_or_else(|| invalid("artifact unavailable on this machine and in Drive"))
    }

    // Enumerate local files instead of cloning the whole registry on every
    // save. Queued writes survive eviction from the 40-item Space overview.
    fn candidates(
        ws: &WorkspaceHost,
        uploads: &Uploads,
    ) -> std::collections::BTreeSet<(String, String)> {
        let mut ids = std::collections::BTreeSet::new();
        for root in std::iter::once(uploads.dir().to_owned()).chain(uploads.read_only_roots()) {
            let files = Artifacts::new(&root);
            if files.root.is_symlink() {
                continue;
            }
            let Ok(dirs) = std::fs::read_dir(&files.root) else {
                continue;
            };
            for dir in dirs.flatten() {
                let Some(thread) = dir.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if !one_file_name(&thread) || dir.path().is_symlink() {
                    continue;
                }
                let Ok(Some(owner)) = ws.thread(&thread) else {
                    continue;
                };
                let Ok(entries) = std::fs::read_dir(dir.path()) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let Some(name) = name.to_str() else { continue };
                    if let Some(id) = name.strip_suffix(".md")
                        && owner.artifacts.iter().any(|a| a.id == id)
                        && ws.artifact_drive_id(&thread, id).is_none()
                    {
                        ids.insert((thread.clone(), id.to_owned()));
                    }
                    if root == uploads.dir()
                        && let Some(id) = name.strip_suffix(".drive.json")
                        && let Ok(path) = files.file(&thread, id)
                        && let Ok(Some(mirror)) = Mirror::load(&path)
                        && (mirror.pending.is_some()
                            || (owner.artifacts.iter().any(|a| a.id == id)
                                && ws.artifact_drive_id(&thread, id).is_none()))
                    {
                        ids.insert((thread.clone(), id.to_owned()));
                    }
                }
            }
        }
        ids
    }

    pub(crate) fn start_sync(ws: &WorkspaceHost, uploads: Uploads) {
        if !ws.edge_expected() {
            return;
        }
        let weak = ws.downgrade();
        let wake = ws.drive().wake.clone();
        let mut synced = ws.watch_registry_synced();
        tokio::spawn(async move {
            let files = Artifacts::new(uploads.dir());
            loop {
                {
                    let Some(ws) = weak.upgrade() else { return };
                    let (ws_copy, roots) = (ws.clone(), uploads.clone());
                    let candidates =
                        tokio::task::spawn_blocking(move || Self::candidates(&ws_copy, &roots))
                            .await
                            .unwrap_or_default();
                    for (thread, id) in candidates {
                        if let Err(err) = files.sync_one(&ws, &uploads, &thread, &id).await {
                            tracing::debug!(%thread,%id,%err,"Drive sync pending");
                        }
                    }
                }
                tokio::select! {
                    _ = wake.notified() => {},
                    result = synced.changed() => if result.is_err() {return},
                    _ = tokio::time::sleep(Duration::from_secs(60)) => {},
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        });
    }
}

#[cfg(test)]
mod tests;
