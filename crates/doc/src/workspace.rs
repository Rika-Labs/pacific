use chrono::{DateTime, Utc};
use loro::{ExportMode, LoroDoc, LoroMap, LoroValue, ToJson};
use serde::{Deserialize, Serialize};

use pacific_proto::{Thread, ThreadConfig, Device, Session, SessionStatus, Space};

use crate::schema::DocError;

pub const WORKSPACE_SCHEMA_VERSION: i64 = 2;

pub fn presence_key(device_id: &str) -> String {
    format!("presence/{device_id}")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceState {
    pub devices: Vec<Device>,
    pub spaces: Vec<Space>,
    #[serde(rename = "chats")]
    pub threads: Vec<Thread>,
    pub sessions: Vec<Session>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeletedSpace {
    pub existed: bool,
    pub thread_ids: Vec<String>,
}

pub struct WorkspaceDoc {
    doc: LoroDoc,
}

impl Default for WorkspaceDoc {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceDoc {
    pub fn new() -> Self {
        Self {
            doc: LoroDoc::new(),
        }
    }

    pub fn from_doc(doc: LoroDoc) -> Self {
        Self { doc }
    }

    pub fn doc(&self) -> &LoroDoc {
        &self.doc
    }

    pub fn export_snapshot(&self) -> Result<Vec<u8>, DocError> {
        self.doc
            .export(ExportMode::Snapshot)
            .map_err(|e| DocError::Schema(e.to_string()))
    }

    pub fn upsert_device(&self, device: &Device) -> Result<(), DocError> {
        let row = self.row("devices", &device.id)?;
        row.insert("id", device.id.as_str())?;
        row.insert("name", device.name.as_str())?;
        row.insert("platform", device.platform.as_str())?;
        set_opt_ms(&row, "lastSeenAt", device.last_seen_at)?;
        set_opt_ms(&row, "createdAt", device.created_at)?;
        set_opt_str(&row, "version", device.version.as_deref())?;
        set_opt_str(
            &row,
            "cursorSdkVersion",
            device.cursor_sdk_version.as_deref(),
        )?;
        set_opt_str(&row, "cursorSdkEngineVersion", device.version.as_deref())?;
        row.insert(
            "capabilities",
            crate::schema::loro_value_from_json(&serde_json::json!(&device.capabilities)),
        )?;
        self.doc.commit();
        Ok(())
    }

    pub fn rename_device(&self, device_id: &str, name: &str) -> Result<bool, DocError> {
        let Some(row) = self.existing_row("devices", device_id) else {
            return Ok(false);
        };
        row.insert("name", name)?;
        self.doc.commit();
        Ok(true)
    }

    pub fn set_device_last_seen(
        &self,
        device_id: &str,
        at: DateTime<Utc>,
    ) -> Result<bool, DocError> {
        let Some(row) = self.existing_row("devices", device_id) else {
            return Ok(false);
        };
        row.insert("lastSeenAt", at.timestamp_millis())?;
        self.doc.commit();
        Ok(true)
    }

    pub fn read_devices(&self) -> Result<Vec<Device>, DocError> {
        let mut devices: Vec<Device> = self
            .read_rows::<RawDevice>("devices")?
            .into_iter()
            .map(Device::from)
            .collect();
        devices.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(devices)
    }

    pub fn upsert_space(&self, space: &Space) -> Result<(), DocError> {
        let row = self.row("spaces", &space.id)?;
        row.insert("id", space.id.as_str())?;
        row.insert("deviceId", space.device_id.as_str())?;
        row.insert("path", space.path.as_str())?;
        set_opt_str(&row, "name", space.name.as_deref())?;
        row.insert("gitDetected", space.git_detected)?;
        set_opt_ms(&row, "gitCheckedAt", space.git_checked_at)?;
        set_opt_str(&row, "checkoutId", space.checkout_id.as_deref())?;
        set_opt_str(&row, "repositoryId", space.repository_id.as_deref())?;
        set_opt_str(&row, "githubRepo", space.github_repo.as_deref())?;
        row.insert("createdAt", space.created_at.timestamp_millis())?;
        self.doc.commit();
        Ok(())
    }

    pub fn space(&self, space_id: &str) -> Result<Option<Space>, DocError> {
        Ok(self.read_spaces()?.into_iter().find(|s| s.id == space_id))
    }

    pub fn read_spaces(&self) -> Result<Vec<Space>, DocError> {
        let mut spaces: Vec<Space> = self
            .read_rows::<RawSpace>("spaces")?
            .into_iter()
            .map(Space::from)
            .collect();
        spaces.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(spaces)
    }

    pub fn rename_space(&self, space_id: &str, name: Option<&str>) -> Result<bool, DocError> {
        let Some(row) = self.existing_row("spaces", space_id) else {
            return Ok(false);
        };
        set_opt_str(&row, "name", name)?;
        self.doc.commit();
        Ok(true)
    }

    pub fn set_space_git(
        &self,
        space_id: &str,
        detected: bool,
        checkout_id: Option<&str>,
        repository_id: Option<&str>,
        github_repo: Option<&str>,
        checked_at: DateTime<Utc>,
    ) -> Result<bool, DocError> {
        let Some(row) = self.existing_row("spaces", space_id) else {
            return Ok(false);
        };
        row.insert("gitDetected", detected)?;
        set_opt_str(&row, "checkoutId", checkout_id)?;
        set_opt_str(&row, "repositoryId", repository_id)?;
        set_opt_str(&row, "githubRepo", github_repo)?;
        row.insert("gitCheckedAt", checked_at.timestamp_millis())?;
        self.doc.commit();
        Ok(true)
    }

    pub fn delete_space(&self, space_id: &str) -> Result<DeletedSpace, DocError> {
        let spaces = self.doc.get_map("spaces");
        let existed = spaces.get(space_id).is_some();
        let thread_ids: Vec<String> = self
            .read_threads()?
            .into_iter()
            .filter(|c| c.space_id.as_deref() == Some(space_id))
            .map(|c| c.id)
            .collect();
        let threads = self.doc.get_map("chats");
        let sessions = self.doc.get_map("sessions");
        for thread_id in &thread_ids {
            threads.delete(thread_id)?;
            sessions.delete(thread_id)?;
        }
        spaces.delete(space_id)?;
        self.doc.commit();
        Ok(DeletedSpace { existed, thread_ids })
    }

    pub fn upsert_thread(&self, thread: &Thread) -> Result<(), DocError> {
        let row = self.row("chats", &thread.id)?;
        row.insert("id", thread.id.as_str())?;
        row.insert("deviceId", thread.device_id.as_str())?;
        set_opt_str(&row, "title", thread.title.as_deref())?;
        row.insert("archived", thread.archived)?;
        set_opt_str(&row, "cwd", thread.cwd.as_deref())?;
        set_opt_str(&row, "branch", thread.branch.as_deref())?;
        set_opt_str(&row, "checkoutId", thread.checkout_id.as_deref())?;
        match &thread.source_context {
            Some(context) => row.insert(
                "sourceContext",
                LoroValue::from(serde_json::to_value(context)?),
            )?,
            None => row.delete("sourceContext")?,
        }
        match &thread.config {
            Some(config) => row.insert("config", LoroValue::from(serde_json::to_value(config)?))?,
            None => row.delete("config")?,
        }
        set_opt_str(
            &row,
            "lastMessagePreview",
            thread.last_message_preview.as_deref(),
        )?;
        set_opt_ms(&row, "lastMessageAt", thread.last_message_at)?;
        row.insert("createdAt", thread.created_at.timestamp_millis())?;
        set_opt_str(&row, "harnessSessionId", thread.harness_session_id.as_deref())?;
        set_opt_str(
            &row,
            "harnessSessionCwd",
            thread.harness_session_cwd.as_deref(),
        )?;
        set_opt_str(
            &row,
            "harnessSessionHarness",
            thread.harness_session_harness.as_deref(),
        )?;
        set_opt_str(&row, "spaceId", thread.space_id.as_deref())?;
        set_opt_str(&row, "parentChatId", thread.parent_thread_id.as_deref())?;
        set_opt_ms(&row, "lastSeenAt", thread.last_seen_at)?;
        set_opt_str(&row, "childKind", thread.child_kind.map(pacific_proto::ChildKind::as_str))?;
        set_opt_str(&row, "rootChatId", thread.root_chat_id.as_deref())?;
        if thread.depth > 0 {
            row.insert("depth", i64::from(thread.depth))?;
        } else {
            row.delete("depth")?;
        }
        set_opt_str(&row, "treePath", thread.tree_path.as_deref())?;
        set_opt_str(
            &row,
            "isolation",
            thread.isolation.as_ref().map(pacific_proto::ThreadIsolation::as_str),
        )?;
        set_opt_str(&row, "stackedOn", thread.stacked_on.as_deref())?;
        if thread.draft {
            row.insert("draft", true)?;
        } else {
            row.delete("draft")?;
        }
        if thread.labels.is_empty() {
            row.delete("labels")?;
        } else {
            row.insert(
                "labels",
                crate::schema::loro_value_from_json(&serde_json::json!(&thread.labels)),
            )?;
        }
        self.doc.commit();
        Ok(())
    }

    pub fn set_thread_seen(&self, thread_id: &str, at: DateTime<Utc>) -> Result<bool, DocError> {
        let Some(row) = self.existing_row("chats", thread_id) else {
            return Ok(false);
        };
        let current = match row.get("lastSeenAt") {
            Some(loro::ValueOrContainer::Value(LoroValue::I64(ms))) => Some(ms),
            _ => None,
        };
        if current.is_some_and(|ms| ms >= at.timestamp_millis()) {
            return Ok(true);
        }
        row.insert("lastSeenAt", at.timestamp_millis())?;
        self.doc.commit();
        Ok(true)
    }

    pub fn thread(&self, thread_id: &str) -> Result<Option<Thread>, DocError> {
        let Some(row) = self.existing_row("chats", thread_id) else {
            return Ok(None);
        };
        let value = row.get_deep_value().to_json_value();
        match serde_json::from_value::<RawThread>(value) {
            Ok(raw) => Ok(Some(raw.into())),
            Err(err) => {
                tracing::warn!(row = %thread_id, error = %err, "skipping malformed thread row");
                Ok(None)
            }
        }
    }

    pub fn read_threads(&self) -> Result<Vec<Thread>, DocError> {
        let mut threads: Vec<Thread> = self
            .read_rows::<RawThread>("chats")?
            .into_iter()
            .map(Thread::from)
            .collect();
        threads.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(threads)
    }

    pub fn rename_thread(&self, thread_id: &str, title: &str) -> Result<bool, DocError> {
        let Some(row) = self.existing_row("chats", thread_id) else {
            return Ok(false);
        };
        row.insert("title", title)?;
        self.doc.commit();
        Ok(true)
    }

    pub fn set_thread_archived(&self, thread_id: &str, archived: bool) -> Result<bool, DocError> {
        let Some(row) = self.existing_row("chats", thread_id) else {
            return Ok(false);
        };
        row.insert("archived", archived)?;
        self.doc.commit();
        Ok(true)
    }

    pub fn set_thread_branch(&self, thread_id: &str, branch: &str) -> Result<bool, DocError> {
        let Some(row) = self.existing_row("chats", thread_id) else {
            return Ok(false);
        };
        row.insert("branch", branch)?;
        self.doc.commit();
        Ok(true)
    }

    pub fn set_thread_source_context(
        &self,
        thread_id: &str,
        context: &pacific_proto::ConversationSourceContext,
    ) -> Result<bool, DocError> {
        let Some(row) = self.existing_row("chats", thread_id) else {
            return Ok(false);
        };
        row.insert(
            "sourceContext",
            LoroValue::from(serde_json::to_value(context)?),
        )?;
        row.insert("branch", context.branch.as_str())?;
        row.insert("checkoutId", context.checkout_id.as_str())?;
        self.doc.commit();
        Ok(true)
    }

    pub fn set_thread_cwd(&self, thread_id: &str, cwd: &str) -> Result<bool, DocError> {
        let Some(row) = self.existing_row("chats", thread_id) else {
            return Ok(false);
        };
        row.insert("cwd", cwd)?;
        self.doc.commit();
        Ok(true)
    }

    pub fn set_thread_checkout(&self, thread_id: &str, checkout_id: &str) -> Result<bool, DocError> {
        let Some(row) = self.existing_row("chats", thread_id) else {
            return Ok(false);
        };
        row.insert("checkoutId", checkout_id)?;
        self.doc.commit();
        Ok(true)
    }

    pub fn set_thread_config(&self, thread_id: &str, config: &ThreadConfig) -> Result<bool, DocError> {
        let Some(row) = self.existing_row("chats", thread_id) else {
            return Ok(false);
        };
        row.insert("config", LoroValue::from(serde_json::to_value(config)?))?;
        self.doc.commit();
        Ok(true)
    }

    pub fn set_thread_harness_session(
        &self,
        thread_id: &str,
        session_id: &str,
        cwd: &str,
        harness: Option<&str>,
    ) -> Result<bool, DocError> {
        let Some(row) = self.existing_row("chats", thread_id) else {
            return Ok(false);
        };
        row.insert("harnessSessionId", session_id)?;
        row.insert("harnessSessionCwd", cwd)?;
        set_opt_str(&row, "harnessSessionHarness", harness)?;
        self.doc.commit();
        Ok(true)
    }

    pub fn set_thread_last_message(
        &self,
        thread_id: &str,
        preview: &str,
        at: DateTime<Utc>,
    ) -> Result<bool, DocError> {
        let Some(row) = self.existing_row("chats", thread_id) else {
            return Ok(false);
        };
        row.insert("lastMessagePreview", preview)?;
        row.insert("lastMessageAt", at.timestamp_millis())?;
        self.doc.commit();
        Ok(true)
    }

    pub fn delete_thread(&self, thread_id: &str) -> Result<bool, DocError> {
        let threads = self.doc.get_map("chats");
        let existed = threads.get(thread_id).is_some();
        threads.delete(thread_id)?;
        self.doc.get_map("sessions").delete(thread_id)?;
        self.doc.commit();
        Ok(existed)
    }

    pub fn upsert_session(&self, session: &Session) -> Result<(), DocError> {
        let row = self.row("sessions", &session.thread_id)?;
        row.insert("chatId", session.thread_id.as_str())?;
        row.insert("deviceId", session.device_id.as_str())?;
        row.insert("status", status_str(session.status))?;
        set_opt_str(
            &row,
            "lastCompletedTurn",
            session.last_completed_turn.as_deref(),
        )?;
        set_opt_ms(&row, "startedAt", session.started_at)?;
        row.insert("updatedAt", session.updated_at.timestamp_millis())?;
        row.insert("runningSubagents", i64::from(session.running_subagents))?;
        match session.last_turn_outcome {
            Some(outcome) => row.insert(
                "lastTurnOutcome",
                LoroValue::from(serde_json::to_value(outcome)?),
            )?,
            None => row.delete("lastTurnOutcome")?,
        }
        match &session.terminal_activity {
            Some(activity) => row.insert(
                "terminalActivity",
                LoroValue::from(serde_json::to_value(activity)?),
            )?,
            None => row.delete("terminalActivity")?,
        }
        self.doc.commit();
        Ok(())
    }

    pub fn read_sessions(&self) -> Result<Vec<Session>, DocError> {
        let mut sessions: Vec<Session> = self
            .read_rows::<RawSession>("sessions")?
            .into_iter()
            .map(Session::from)
            .collect();
        sessions.sort_by(|a, b| a.thread_id.cmp(&b.thread_id));
        Ok(sessions)
    }

    pub fn read_all(&self) -> Result<WorkspaceState, DocError> {
        Ok(WorkspaceState {
            devices: self.read_devices()?,
            spaces: self.read_spaces()?,
            threads: self.read_threads()?,
            sessions: self.read_sessions()?,
        })
    }

    pub fn ensure_schema_version(&self) -> Result<i64, DocError> {
        let meta = self.doc.get_map("meta");
        let current = match meta.get("schemaVersion") {
            Some(loro::ValueOrContainer::Value(LoroValue::I64(v))) => Some(v),
            _ => None,
        };
        match current {
            Some(v) if v >= WORKSPACE_SCHEMA_VERSION => Ok(v),
            _ => {
                meta.insert("schemaVersion", WORKSPACE_SCHEMA_VERSION)?;
                self.doc.commit();
                Ok(WORKSPACE_SCHEMA_VERSION)
            }
        }
    }

    fn row(&self, container: &str, key: &str) -> Result<LoroMap, DocError> {
        let parent = self.doc.get_map(container);
        match parent.get(key) {
            Some(loro::ValueOrContainer::Container(loro::Container::Map(map))) => Ok(map),
            _ => Ok(parent.insert_container(key, LoroMap::new())?),
        }
    }

    fn existing_row(&self, container: &str, key: &str) -> Option<LoroMap> {
        match self.doc.get_map(container).get(key) {
            Some(loro::ValueOrContainer::Container(loro::Container::Map(map))) => Some(map),
            _ => None,
        }
    }

    fn read_rows<T: serde::de::DeserializeOwned>(
        &self,
        container: &str,
    ) -> Result<Vec<T>, DocError> {
        let value = self.doc.get_map(container).get_deep_value().to_json_value();
        let serde_json::Value::Object(rows) = value else {
            return Ok(Vec::new());
        };
        let mut out = Vec::with_capacity(rows.len());
        for (key, row) in rows {
            match serde_json::from_value::<T>(row) {
                Ok(parsed) => out.push(parsed),
                Err(err) => {
                    tracing::warn!(container, row = %key, error = %err, "skipping malformed workspace row");
                }
            }
        }
        Ok(out)
    }
}

fn set_opt_str(row: &LoroMap, key: &str, value: Option<&str>) -> Result<(), DocError> {
    match value {
        Some(v) => row.insert(key, v)?,
        None => row.delete(key)?,
    }
    Ok(())
}

fn set_opt_ms(row: &LoroMap, key: &str, value: Option<DateTime<Utc>>) -> Result<(), DocError> {
    match value {
        Some(at) => row.insert(key, at.timestamp_millis())?,
        None => row.delete(key)?,
    }
    Ok(())
}

fn status_str(status: SessionStatus) -> &'static str {
    match status {
        SessionStatus::Idle => "idle",
        SessionStatus::Working => "working",
        SessionStatus::AwaitingInput => "awaitingInput",
        SessionStatus::Errored => "errored",
    }
}

fn dt(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or(DateTime::UNIX_EPOCH)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawDevice {
    id: String,
    name: String,
    platform: String,
    #[serde(default)]
    last_seen_at: Option<i64>,
    #[serde(default)]
    created_at: Option<i64>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    cursor_sdk_version: Option<String>,
    #[serde(default)]
    cursor_sdk_engine_version: Option<String>,
    #[serde(default)]
    capabilities: Vec<String>,
}

impl From<RawDevice> for Device {
    fn from(raw: RawDevice) -> Self {
        let sdk_version = raw
            .cursor_sdk_version
            .filter(|_| raw.version.is_some() && raw.version == raw.cursor_sdk_engine_version);
        Device {
            id: raw.id,
            name: raw.name,
            platform: raw.platform,
            last_seen_at: raw.last_seen_at.map(dt),
            created_at: raw.created_at.map(dt),
            version: raw.version,
            cursor_sdk_version: sdk_version,
            capabilities: raw.capabilities,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawSpace {
    id: String,
    device_id: String,
    path: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    git_detected: bool,
    #[serde(default)]
    git_checked_at: Option<i64>,
    #[serde(default)]
    checkout_id: Option<String>,
    #[serde(default)]
    repository_id: Option<String>,
    github_repo: Option<String>,
    #[serde(default)]
    icon: Option<serde_json::Value>,
    #[serde(default)]
    created_at: i64,
}

impl From<RawSpace> for Space {
    fn from(raw: RawSpace) -> Self {
        let icon = raw
            .icon
            .and_then(|v| serde_json::from_value::<pacific_proto::SpaceIcon>(v).ok())
            .and_then(|icon| icon.normalized().ok().flatten());
        Space {
            icon,
            id: raw.id,
            device_id: raw.device_id,
            path: raw.path,
            name: raw.name,
            git_detected: raw.git_detected,
            git_checked_at: raw.git_checked_at.map(dt),
            checkout_id: raw.checkout_id,
            repository_id: raw.repository_id,
            github_repo: raw.github_repo,
            created_at: dt(raw.created_at),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawThread {
    id: String,
    device_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    archived: bool,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    checkout_id: Option<String>,
    #[serde(default)]
    source_context: Option<pacific_proto::ConversationSourceContext>,
    #[serde(default, deserialize_with = "lenient_thread_config")]
    config: Option<ThreadConfig>,
    #[serde(default)]
    last_message_preview: Option<String>,
    #[serde(default)]
    last_message_at: Option<i64>,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    harness_session_id: Option<String>,
    #[serde(default)]
    harness_session_cwd: Option<String>,
    #[serde(default)]
    harness_session_harness: Option<String>,
    #[serde(default)]
    space_id: Option<String>,
    #[serde(default)]
    last_seen_at: Option<i64>,
    #[serde(default)]
    room_gen: Option<u32>,
    #[serde(rename = "parentChatId")]
    #[serde(default)]
    parent_thread_id: Option<String>,
    #[serde(default, deserialize_with = "pacific_proto::lenient_child_kind")]
    child_kind: Option<pacific_proto::ChildKind>,
    #[serde(default)]
    sleep_until: Option<i64>,
    #[serde(default)]
    slept_at: Option<i64>,
    #[serde(default)]
    sleep_woke_at: Option<i64>,
    #[serde(default)]
    host_epoch: u64,
    #[serde(default)]
    dormant_cloud_device_id: Option<String>,
    #[serde(default, deserialize_with = "pacific_proto::lenient_thread_role")]
    role: Option<pacific_proto::ThreadRole>,
    #[serde(default)]
    goal: Option<String>,
    #[serde(default)]
    coordinator_id: Option<String>,
    #[serde(default)]
    archived_at: Option<i64>,
    #[serde(default, deserialize_with = "lenient_artifacts")]
    artifacts: Vec<RawArtifact>,
    #[serde(default)]
    opening: Option<bool>,
    #[serde(default)]
    root_chat_id: Option<String>,
    #[serde(default, deserialize_with = "lenient_depth")]
    depth: i64,
    #[serde(default)]
    tree_path: Option<String>,
    #[serde(default, deserialize_with = "pacific_proto::lenient_thread_isolation")]
    isolation: Option<pacific_proto::ThreadIsolation>,
    #[serde(default)]
    stacked_on: Option<String>,
    #[serde(default, deserialize_with = "lenient_draft")]
    draft: bool,
    #[serde(default, deserialize_with = "lenient_labels")]
    labels: Vec<String>,
}

fn lenient_depth<'de, D>(deserializer: D) -> Result<i64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value
        .as_ref()
        .and_then(|v| v.as_i64().or_else(|| v.as_u64().and_then(|u| i64::try_from(u).ok())))
        .unwrap_or(0))
}

fn lenient_draft<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.as_ref().and_then(serde_json::Value::as_bool).unwrap_or(false))
}

fn lenient_labels<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::Array(items)) => items
            .into_iter()
            .filter_map(|v| match v {
                serde_json::Value::String(s) => Some(s),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    })
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct RawArtifact {
    id: String,
    title: String,
    at: i64,
}

impl From<&pacific_proto::ThreadArtifact> for RawArtifact {
    fn from(artifact: &pacific_proto::ThreadArtifact) -> Self {
        RawArtifact {
            id: artifact.id.clone(),
            title: artifact.title.clone(),
            at: artifact.at.timestamp_millis(),
        }
    }
}

fn lenient_artifacts<'de, D>(deserializer: D) -> Result<Vec<RawArtifact>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::Array(items)) => {
            items.into_iter().filter_map(|item| serde_json::from_value(item).ok()).collect()
        }
        _ => Vec::new(),
    })
}

fn lenient_thread_config<'de, D>(deserializer: D) -> Result<Option<ThreadConfig>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| match serde_json::from_value::<ThreadConfig>(value) {
        Ok(config) => Some(config),
        Err(err) => {
            tracing::warn!(error = %err, "thread config from a newer peer; showing the row without it");
            None
        }
    }))
}

impl From<RawThread> for Thread {
    fn from(raw: RawThread) -> Self {
        Thread {
            id: raw.id,
            device_id: raw.device_id,
            title: raw.title,
            archived: raw.archived,
            cwd: raw.cwd,
            branch: raw.branch,
            checkout_id: raw.checkout_id,
            source_context: raw.source_context,
            config: raw.config,
            last_message_preview: raw.last_message_preview,
            last_message_at: raw.last_message_at.map(dt),
            created_at: dt(raw.created_at),
            harness_session_id: raw.harness_session_id,
            harness_session_cwd: raw.harness_session_cwd,
            harness_session_harness: raw.harness_session_harness,
            space_id: raw.space_id,
            last_seen_at: raw.last_seen_at.map(dt),
            room_gen: raw.room_gen,
            parent_thread_id: raw.parent_thread_id,
            child_kind: raw.child_kind,
            sleep: raw.sleep_until.map(|until| pacific_proto::ThreadSleep {
                until: dt(until),
                at: dt(raw.slept_at.unwrap_or(until)),
                woke_at: raw.sleep_woke_at.map(dt),
            }),
            host_epoch: raw.host_epoch,
            dormant_cloud_device_id: raw.dormant_cloud_device_id,
            role: raw.role,
            goal: raw.goal,
            coordinator_id: raw.coordinator_id,
            archived_at: raw.archived_at.filter(|_| raw.archived).map(dt),
            artifacts: raw
                .artifacts
                .into_iter()
                .map(|artifact| pacific_proto::ThreadArtifact {
                    id: artifact.id,
                    title: artifact.title,
                    at: dt(artifact.at),
                })
                .collect(),
            opening: raw.opening.unwrap_or_default(),
            root_chat_id: raw.root_chat_id,
            depth: raw.depth.clamp(0, i64::from(u8::MAX)) as u8,
            tree_path: raw.tree_path,
            isolation: raw.isolation,
            stacked_on: raw.stacked_on,
            draft: raw.draft,
            labels: raw.labels,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawSession {
    #[serde(default)]
    last_turn_outcome: Option<pacific_proto::NativeTurnOutcome>,
    #[serde(default)]
    terminal_activity: Option<pacific_proto::TerminalActivity>,
    #[serde(default)]
    last_completed_turn: Option<String>,
    #[serde(rename = "chatId")]
    thread_id: String,
    device_id: String,
    status: SessionStatus,
    #[serde(default)]
    started_at: Option<i64>,
    #[serde(default)]
    updated_at: i64,
    #[serde(default)]
    running_subagents: u32,
    #[serde(default)]
    background_tasks: Vec<pacific_proto::BackgroundTask>,
    #[serde(default, deserialize_with = "lenient_waiting")]
    waiting: Option<pacific_proto::SessionWaiting>,
    #[serde(default)]
    blocked_on_wait: bool,
}

fn lenient_waiting<'de, D>(deserializer: D) -> Result<Option<pacific_proto::SessionWaiting>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
}

impl From<RawSession> for Session {
    fn from(raw: RawSession) -> Self {
        Session {
            last_completed_turn: raw.last_completed_turn,
            thread_id: raw.thread_id,
            device_id: raw.device_id,
            status: raw.status,
            started_at: raw.started_at.map(dt),
            updated_at: dt(raw.updated_at),
            last_turn_outcome: raw.last_turn_outcome,
            terminal_activity: raw.terminal_activity,
            running_subagents: raw.running_subagents,
            background_tasks: raw.background_tasks,
            waiting: raw.waiting,
            blocked_on_wait: raw.blocked_on_wait,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pacific_proto::{HarnessId, SandboxLevel};

    fn ts(ms: i64) -> DateTime<Utc> {
        dt(ms)
    }

    fn device(id: &str, name: &str) -> Device {
        Device {
            id: id.into(),
            name: name.into(),
            platform: "linux".into(),
            last_seen_at: Some(ts(1_000)),
            created_at: Some(ts(500)),
            version: Some("0.1.0".into()),
            cursor_sdk_version: None,
            capabilities: Vec::new(),
        }
    }

    #[test]
    fn remote_sdk_version_survives_sync_and_old_engines_remain_unknown() {
        let local = WorkspaceDoc::new();
        let mut row = device("remote", "remote engine");
        row.cursor_sdk_version = Some("1.0.31".into());
        local.upsert_device(&row).unwrap();
        let remote = WorkspaceDoc::new();
        remote
            .doc()
            .import(&local.export_snapshot().unwrap())
            .unwrap();
        assert_eq!(
            remote.read_devices().unwrap()[0]
                .cursor_sdk_version
                .as_deref(),
            Some("1.0.31")
        );
        remote
            .row("devices", "remote")
            .unwrap()
            .insert("version", "0.0.1")
            .unwrap();
        remote.doc().commit();
        assert_eq!(remote.read_devices().unwrap()[0].cursor_sdk_version, None);
        row.cursor_sdk_version = None;
        remote.upsert_device(&row).unwrap();
        assert_eq!(remote.read_devices().unwrap()[0].cursor_sdk_version, None);
    }

    fn thread(id: &str, device_id: &str) -> Thread {
        Thread {
            id: id.into(),
            device_id: device_id.into(),
            title: Some("First thread".into()),
            archived: false,
            cwd: Some("/tmp/repo".into()),
            branch: Some("main".into()),
            checkout_id: None,
            source_context: None,
            config: Some(ThreadConfig {
                harness: HarnessId::Mock,
                model: Some("mock-1".into()),
                reasoning: None,
                unrecognized_reasoning: None,
                unrecognized_sandbox: None,
                model_options: Default::default(),
                sandbox: SandboxLevel::WorkspaceWrite,
                access: Default::default(),
                plan: false,
            }),
            last_message_preview: None,
            last_message_at: None,
            created_at: ts(2_000),
            harness_session_id: None,
            harness_session_cwd: None,
            harness_session_harness: None,
            parent_thread_id: Some("parent-thread".into()),
            child_kind: None,
            space_id: None,
            last_seen_at: None,
            room_gen: None,
            sleep: None,
            host_epoch: 0,
            dormant_cloud_device_id: None,
            role: None,
            goal: None,
            coordinator_id: None,
            archived_at: None,
            artifacts: Vec::new(),
            opening: false,
            root_chat_id: None,
            depth: 0,
            tree_path: None,
            isolation: None,
            stacked_on: None,
            draft: false,
            labels: Vec::new(),
        }
    }

    fn space(id: &str, device_id: &str, path: &str) -> Space {
        Space {
            id: id.into(),
            device_id: device_id.into(),
            path: path.into(),
            name: None,
            git_detected: false,
            git_checked_at: None,
            checkout_id: None,
            repository_id: None,
            github_repo: None,
            icon: None,
            created_at: ts(1_500),
        }
    }

    fn session(thread_id: &str, device_id: &str, status: SessionStatus) -> Session {
        Session {
            last_completed_turn: None,
            thread_id: thread_id.into(),
            device_id: device_id.into(),
            status,
            started_at: Some(ts(3_000)),
            updated_at: ts(3_500),
            last_turn_outcome: None,
            terminal_activity: None,
            running_subagents: 0,
            background_tasks: Vec::new(),
            waiting: None,
            blocked_on_wait: false,
        }
    }

    fn cross_sync(a: &WorkspaceDoc, b: &WorkspaceDoc) {
        let a_update = a
            .doc()
            .export(ExportMode::updates(&b.doc().oplog_vv()))
            .expect("export a");
        let b_update = b
            .doc()
            .export(ExportMode::updates(&a.doc().oplog_vv()))
            .expect("export b");
        b.doc().import(&a_update).expect("import into b");
        a.doc().import(&b_update).expect("import into a");
    }

    #[test]
    fn set_thread_config_round_trips_and_ignores_missing_rows() {
        let ws = WorkspaceDoc::new();
        ws.upsert_thread(&thread("thread-1", "dev-a")).unwrap();
        let mut options = serde_json::Map::new();
        options.insert(
            "contextWindow".into(),
            serde_json::Value::String("1m".into()),
        );
        let config = ThreadConfig {
            harness: HarnessId::ClaudeCode,
            model: Some("claude-fable-5".into()),
            reasoning: Some(pacific_proto::ReasoningLevel::XHigh),
            unrecognized_reasoning: None,
            unrecognized_sandbox: None,
            model_options: options,
            sandbox: SandboxLevel::WorkspaceWrite,
            access: Default::default(),
            plan: false,
        };
        assert!(ws.set_thread_config("thread-1", &config).unwrap());
        let row = ws.thread("thread-1").unwrap().expect("row exists");
        assert_eq!(row.config, Some(config.clone()));
        assert!(!ws.set_thread_config("nope", &config).unwrap());
        assert!(ws.thread("nope").unwrap().is_none());
    }

    #[test]
    fn meta_harness_thread_fields_round_trip_and_default_on_legacy_rows() {
        let ws = WorkspaceDoc::new();
        let mut rich = thread("thread-meta", "dev-a");
        rich.root_chat_id = Some("root-chat".into());
        rich.depth = 3;
        rich.tree_path = Some("1.2.1".into());
        rich.isolation = Some(pacific_proto::ThreadIsolation::Worktree);
        rich.stacked_on = Some("child-parent".into());
        rich.draft = true;
        rich.labels = vec!["wave-1".into(), "swarm".into()];
        ws.upsert_thread(&rich).unwrap();

        let restored = ws.thread("thread-meta").unwrap().expect("thread exists");
        assert_eq!(restored, rich);

        // Clearing fields removes them cleanly on upsert.
        rich.root_chat_id = None;
        rich.depth = 0;
        rich.tree_path = None;
        rich.isolation = None;
        rich.stacked_on = None;
        rich.draft = false;
        rich.labels.clear();
        ws.upsert_thread(&rich).unwrap();
        let cleared = ws.thread("thread-meta").unwrap().expect("thread exists");
        assert_eq!(cleared, rich);

        // Legacy row lacking all meta-harness keys deserializes with defaults.
        let legacy = ws.row("chats", "legacy-thread").unwrap();
        legacy.insert("id", "legacy-thread").unwrap();
        legacy.insert("deviceId", "dev-a").unwrap();
        legacy.insert("createdAt", 2_000_i64).unwrap();
        ws.doc.commit();
        let parsed = ws.thread("legacy-thread").unwrap().expect("legacy thread exists");
        assert_eq!(parsed.root_chat_id, None);
        assert_eq!(parsed.depth, 0);
        assert_eq!(parsed.tree_path, None);
        assert_eq!(parsed.isolation, None);
        assert_eq!(parsed.stacked_on, None);
        assert!(!parsed.draft);
        assert!(parsed.labels.is_empty());

        // Unknown isolation value from a newer peer degrades to None without dropping the row.
        legacy.insert("isolation", "future-vm").unwrap();
        ws.doc.commit();
        let future = ws.thread("legacy-thread").unwrap().expect("row preserved");
        assert_eq!(future.isolation, None);

        // Explicit null or mismatched types on depth/draft/labels fall back cleanly.
        let malformed: RawThread = serde_json::from_value(serde_json::json!({
            "id": "malformed",
            "deviceId": "dev-a",
            "createdAt": 3000,
            "depth": null,
            "draft": "yes",
            "labels": ["ok", 42, null, "keep"]
        }))
        .unwrap();
        let malformed_thread = Thread::from(malformed);
        assert_eq!(malformed_thread.depth, 0);
        assert!(!malformed_thread.draft);
        assert_eq!(malformed_thread.labels, vec!["ok", "keep"]);

        let null_labels: RawThread = serde_json::from_value(serde_json::json!({
            "id": "null-labels",
            "deviceId": "dev-a",
            "createdAt": 3000,
            "depth": "deep",
            "draft": null,
            "labels": null
        }))
        .unwrap();
        let null_labels_thread = Thread::from(null_labels);
        assert_eq!(null_labels_thread.depth, 0);
        assert!(!null_labels_thread.draft);
        assert!(null_labels_thread.labels.is_empty());
    }

    #[test]
    fn thread_config_keeps_its_model_and_level_when_the_level_is_from_a_newer_peer() {
        let ws = WorkspaceDoc::new();
        ws.upsert_thread(&thread("thread-1", "dev-a")).unwrap();
        let row = ws.existing_row("chats", "thread-1").unwrap();
        row.insert(
            "config",
            LoroValue::from(serde_json::json!({
                "harness": "codex",
                "model": "gpt-6.3-astra",
                "reasoning": "hyperfocus",
                "modelOptions": {},
                "sandbox": "workspace-write"
            })),
        )
        .unwrap();
        ws.doc.commit();
        let config = ws
            .thread("thread-1")
            .unwrap()
            .unwrap()
            .config
            .expect("an unknown level must not drop the whole config");
        assert_eq!(config.harness, HarnessId::Codex);
        assert_eq!(config.model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(config.reasoning, None);
        assert_eq!(config.reasoning_wire().as_deref(), Some("hyperfocus"));

        let changed = ThreadConfig {
            model: Some("gpt-6.2-sol".into()),
            ..config
        };
        assert!(ws.set_thread_config("thread-1", &changed).unwrap());
        let config = ws.thread("thread-1").unwrap().unwrap().config.unwrap();
        assert_eq!(config.model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(config.reasoning_wire().as_deref(), Some("hyperfocus"));
    }

    #[test]
    fn thread_config_keeps_its_model_when_the_provider_or_sandbox_is_from_a_newer_peer() {
        let ws = WorkspaceDoc::new();
        ws.upsert_thread(&thread("thread-1", "dev-a")).unwrap();
        let raw = serde_json::json!({
            "harness": "nova-code",
            "model": "nova-2",
            "reasoning": "persistent",
            "modelOptions": {},
            "sandbox": "network-jail",
            "access": "supervised",
            "plan": true
        });
        let row = ws.existing_row("chats", "thread-1").unwrap();
        row.insert("config", LoroValue::from(raw.clone())).unwrap();
        ws.doc.commit();
        let config = ws
            .thread("thread-1")
            .unwrap()
            .unwrap()
            .config
            .expect("an unknown provider or sandbox must not drop the whole config");
        assert_eq!(config.harness.as_str(), "nova-code");
        assert_eq!(config.model.as_deref(), Some("nova-2"));
        assert_eq!(config.reasoning_wire().as_deref(), Some("persistent"));
        assert_eq!(config.sandbox_wire(), "network-jail");
        assert_eq!(config.access, pacific_proto::AccessMode::Supervised);
        assert!(config.plan);

        assert!(ws.set_thread_config("thread-1", &config).unwrap());
        let back = ws.thread("thread-1").unwrap().unwrap().config.unwrap();
        assert_eq!(serde_json::to_value(&back).unwrap(), raw);
    }

    #[test]
    fn conversation_source_context_round_trips_with_legacy_fields() {
        let ws = WorkspaceDoc::new();
        ws.upsert_thread(&thread("thread-1", "dev-a")).unwrap();
        let context = pacific_proto::ConversationSourceContext {
            checkout_id: "checkout-a".into(),
            repo_root: "/repo".into(),
            cwd: "/repo/worktree".into(),
            branch: "feature/sidebar".into(),
            head_sha: Some("abc123".into()),
            observed_at: ts(8_000),
        };
        assert!(ws.set_thread_source_context("thread-1", &context).unwrap());
        let row = ws.thread("thread-1").unwrap().expect("row exists");
        assert_eq!(row.source_context, Some(context));
        assert_eq!(row.branch.as_deref(), Some("feature/sidebar"));
        assert_eq!(row.checkout_id.as_deref(), Some("checkout-a"));
    }

    #[test]
    fn completion_marker_survives_workspace_sync_and_legacy_rows() {
        let ws = WorkspaceDoc::new();
        let mut row = session("thread-1", "dev-a", SessionStatus::Idle);
        row.last_completed_turn = Some("turn-one".into());
        ws.upsert_session(&row).unwrap();
        assert_eq!(ws.read_sessions().unwrap(), vec![row.clone()]);
        row.status = SessionStatus::Working;
        ws.upsert_session(&row).unwrap();
        assert_eq!(ws.read_sessions().unwrap(), vec![row]);
        ws.row("sessions", "thread-1")
            .unwrap()
            .delete("lastCompletedTurn")
            .unwrap();
        assert_eq!(ws.read_sessions().unwrap()[0].last_completed_turn, None);
    }

    #[test]
    fn a_child_kind_round_trips() {
        let ws = WorkspaceDoc::new();
        let mut sub = thread("thread-1", "dev-a");
        sub.child_kind = Some(pacific_proto::ChildKind::Subagent);
        ws.upsert_thread(&sub).unwrap();
        assert_eq!(ws.thread("thread-1").unwrap(), Some(sub.clone()));
        sub.child_kind = None;
        ws.upsert_thread(&sub).unwrap();
        assert_eq!(ws.thread("thread-1").unwrap().unwrap().child_kind, None);
    }

    #[test]
    fn rows_round_trip() {
        let ws = WorkspaceDoc::new();
        let mut device = device("dev-a", "laptop");
        device.capabilities = vec![pacific_proto::capabilities::MESSAGE_QUEUE_V1.into()];
        ws.upsert_device(&device).unwrap();
        ws.upsert_thread(&thread("thread-1", "dev-a")).unwrap();
        ws.upsert_session(&session("thread-1", "dev-a", SessionStatus::Working))
            .unwrap();

        let state = ws.read_all().unwrap();
        assert_eq!(state.devices, vec![device]);
        assert_eq!(state.threads, vec![thread("thread-1", "dev-a")]);
        assert_eq!(
            state.sessions,
            vec![session("thread-1", "dev-a", SessionStatus::Working)]
        );

        let mut busy = session("thread-1", "dev-a", SessionStatus::Working);
        busy.running_subagents = 4;
        ws.upsert_session(&busy).unwrap();
        assert_eq!(ws.read_sessions().unwrap(), vec![busy]);
        ws.upsert_session(&session("thread-1", "dev-a", SessionStatus::Working))
            .unwrap();

        let mut updated = thread("thread-1", "dev-a");
        updated.title = None;
        updated.last_message_preview = Some("hello".into());
        updated.last_message_at = Some(ts(9_000));
        ws.upsert_thread(&updated).unwrap();
        let threads = ws.read_threads().unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].title, None);
        assert_eq!(threads[0].last_message_preview.as_deref(), Some("hello"));
    }

    #[test]
    fn snapshot_round_trips_between_docs() {
        let ws = WorkspaceDoc::new();
        ws.upsert_device(&device("dev-a", "laptop")).unwrap();
        ws.upsert_thread(&thread("thread-1", "dev-a")).unwrap();
        let bytes = ws.export_snapshot().unwrap();

        let other = LoroDoc::new();
        other.import(&bytes).unwrap();
        let restored = WorkspaceDoc::from_doc(other);
        assert_eq!(restored.read_all().unwrap(), ws.read_all().unwrap());
    }

    #[test]
    fn field_mutators_round_trip() {
        let ws = WorkspaceDoc::new();
        ws.upsert_device(&device("dev-a", "laptop")).unwrap();
        ws.upsert_thread(&thread("thread-1", "dev-a")).unwrap();

        assert!(ws.rename_thread("thread-1", "Renamed").unwrap());
        assert!(ws.set_thread_archived("thread-1", true).unwrap());
        assert!(
            ws.set_thread_last_message("thread-1", "preview text", ts(5_000))
                .unwrap()
        );
        assert!(ws.rename_device("dev-a", "workstation").unwrap());
        assert!(ws.set_device_last_seen("dev-a", ts(6_000)).unwrap());
        assert!(!ws.rename_thread("nope", "x").unwrap());
        assert!(!ws.set_thread_archived("nope", true).unwrap());
        assert!(!ws.rename_device("nope", "x").unwrap());

        let thread = ws.thread("thread-1").unwrap().unwrap();
        assert_eq!(thread.title.as_deref(), Some("Renamed"));
        assert!(thread.archived);
        assert_eq!(thread.last_message_preview.as_deref(), Some("preview text"));
        assert_eq!(thread.last_message_at, Some(ts(5_000)));
        let dev = &ws.read_devices().unwrap()[0];
        assert_eq!(dev.name, "workstation");
        assert_eq!(dev.last_seen_at, Some(ts(6_000)));
    }

    #[test]
    fn delete_thread_tombstones_row_and_session() {
        let ws = WorkspaceDoc::new();
        ws.upsert_thread(&thread("thread-1", "dev-a")).unwrap();
        ws.upsert_session(&session("thread-1", "dev-a", SessionStatus::Idle))
            .unwrap();
        assert!(ws.delete_thread("thread-1").unwrap());
        assert!(ws.read_threads().unwrap().is_empty());
        assert!(ws.read_sessions().unwrap().is_empty());
        assert!(!ws.delete_thread("thread-1").unwrap());
    }

    #[test]
    fn two_peers_converge_on_disjoint_rows() {
        let a = WorkspaceDoc::new();
        let b = WorkspaceDoc::new();
        a.upsert_device(&device("dev-a", "laptop")).unwrap();
        a.upsert_thread(&thread("thread-a", "dev-a")).unwrap();
        a.upsert_session(&session("thread-a", "dev-a", SessionStatus::Working))
            .unwrap();
        b.upsert_device(&device("dev-b", "vps")).unwrap();
        b.upsert_thread(&thread("thread-b", "dev-b")).unwrap();

        cross_sync(&a, &b);

        let sa = a.read_all().unwrap();
        let sb = b.read_all().unwrap();
        assert_eq!(sa, sb);
        assert_eq!(
            sa.devices.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
            vec!["dev-a", "dev-b"]
        );
        assert_eq!(
            sa.threads.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
            vec!["thread-a", "thread-b"]
        );
        assert_eq!(sa.sessions.len(), 1);
    }

    #[test]
    fn spaces_round_trip_and_mutate() {
        let ws = WorkspaceDoc::new();
        ws.upsert_space(&space("sp-1", "dev-a", "/home/u/project"))
            .unwrap();
        let row = ws.space("sp-1").unwrap().expect("row exists");
        assert_eq!(row.display_name(), "project");
        assert!(!row.git_detected);

        assert!(ws.rename_space("sp-1", Some("My Project")).unwrap());
        assert_eq!(
            ws.space("sp-1").unwrap().unwrap().display_name(),
            "My Project"
        );
        assert!(ws.rename_space("sp-1", None).unwrap());
        assert_eq!(ws.space("sp-1").unwrap().unwrap().display_name(), "project");

        assert!(
            ws.set_space_git(
                "sp-1",
                true,
                Some("checkout-abc"),
                Some("github.com/owner/project"),
                Some("acme/app"),
                ts(4_000),
            )
            .unwrap()
        );
        let row = ws.space("sp-1").unwrap().unwrap();
        assert!(row.git_detected);
        assert_eq!(row.checkout_id.as_deref(), Some("checkout-abc"));
        assert_eq!(
            row.repository_id.as_deref(),
            Some("github.com/owner/project")
        );
        assert_eq!(row.github_repo.as_deref(), Some("acme/app"));
        assert_eq!(row.git_checked_at, Some(ts(4_000)));

        assert!(!ws.rename_space("nope", Some("x")).unwrap());
        assert!(
            !ws.set_space_git("nope", true, None, None, None, ts(1))
                .unwrap()
        );
    }

    #[test]
    fn delete_space_cascades_and_converges_across_peers() {
        let a = WorkspaceDoc::new();
        a.upsert_space(&space("sp-1", "dev-a", "/tmp/one")).unwrap();
        a.upsert_space(&space("sp-2", "dev-a", "/tmp/two")).unwrap();
        let mut in_space = thread("thread-1", "dev-a");
        in_space.space_id = Some("sp-1".into());
        let mut other = thread("thread-2", "dev-a");
        other.space_id = Some("sp-2".into());
        a.upsert_thread(&in_space).unwrap();
        a.upsert_thread(&other).unwrap();
        a.upsert_session(&session("thread-1", "dev-a", SessionStatus::Working))
            .unwrap();

        let b = WorkspaceDoc::from_doc({
            let d = LoroDoc::new();
            d.import(&a.export_snapshot().unwrap()).unwrap();
            d
        });

        let deleted = a.delete_space("sp-1").unwrap();
        assert!(deleted.existed);
        assert_eq!(deleted.thread_ids, vec!["thread-1".to_string()]);
        cross_sync(&a, &b);

        for ws in [&a, &b] {
            let state = ws.read_all().unwrap();
            assert_eq!(
                state
                    .spaces
                    .iter()
                    .map(|s| s.id.as_str())
                    .collect::<Vec<_>>(),
                vec!["sp-2"]
            );
            assert_eq!(
                state
                    .threads
                    .iter()
                    .map(|c| c.id.as_str())
                    .collect::<Vec<_>>(),
                vec!["thread-2"]
            );
            assert!(state.sessions.is_empty());
        }
        let again = b.delete_space("sp-1").unwrap();
        assert!(!again.existed);
        assert!(again.thread_ids.is_empty());
    }

    #[test]
    fn thread_seen_is_monotonic_and_settles_lww() {
        let a = WorkspaceDoc::new();
        a.upsert_thread(&thread("thread-1", "dev-a")).unwrap();
        assert!(a.set_thread_seen("thread-1", ts(5_000)).unwrap());
        assert_eq!(
            a.thread("thread-1").unwrap().unwrap().last_seen_at,
            Some(ts(5_000))
        );
        let before = a.doc().oplog_vv();
        assert!(a.set_thread_seen("thread-1", ts(4_000)).unwrap());
        assert_eq!(a.doc().oplog_vv(), before);
        assert_eq!(
            a.thread("thread-1").unwrap().unwrap().last_seen_at,
            Some(ts(5_000))
        );
        assert!(!a.set_thread_seen("nope", ts(1)).unwrap());

        let b = WorkspaceDoc::from_doc({
            let d = LoroDoc::new();
            d.import(&a.export_snapshot().unwrap()).unwrap();
            d
        });
        a.set_thread_seen("thread-1", ts(9_000)).unwrap();
        b.set_thread_seen("thread-1", ts(9_001)).unwrap();
        cross_sync(&a, &b);
        let seen_a = a.thread("thread-1").unwrap().unwrap().last_seen_at;
        let seen_b = b.thread("thread-1").unwrap().unwrap().last_seen_at;
        assert_eq!(seen_a, seen_b);
        assert!(matches!(seen_a, Some(t) if t == ts(9_000) || t == ts(9_001)));
    }

    #[test]
    fn schema_version_stamp_is_idempotent() {
        let ws = WorkspaceDoc::new();
        assert_eq!(
            ws.ensure_schema_version().unwrap(),
            WORKSPACE_SCHEMA_VERSION
        );
        let before = ws.doc().oplog_vv();
        assert_eq!(
            ws.ensure_schema_version().unwrap(),
            WORKSPACE_SCHEMA_VERSION
        );
        assert_eq!(ws.doc().oplog_vv(), before);
    }

    #[test]
    fn concurrent_rename_settles_lww_on_both_peers() {
        let a = WorkspaceDoc::new();
        a.upsert_thread(&thread("thread-1", "dev-a")).unwrap();
        let b = WorkspaceDoc::from_doc({
            let d = LoroDoc::new();
            d.import(&a.export_snapshot().unwrap()).unwrap();
            d
        });

        a.rename_thread("thread-1", "from a").unwrap();
        b.rename_thread("thread-1", "from b").unwrap();
        cross_sync(&a, &b);

        let title_a = a.thread("thread-1").unwrap().unwrap().title;
        let title_b = b.thread("thread-1").unwrap().unwrap().title;
        assert_eq!(title_a, title_b);
        assert!(matches!(
            title_a.as_deref(),
            Some("from a") | Some("from b")
        ));
        assert_eq!(a.thread("thread-1").unwrap().unwrap().device_id, "dev-a");
    }
}
