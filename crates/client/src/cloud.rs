use chrono::Utc;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use pacific_proto::{
    BillingLink, BillingStatus, CloudSession, CloudSessions, CloudSnapshotInfo, CloudSnapshots,
    CloudState, CloudStatus, GithubConnectProgress, GithubDeviceFlow, GithubRepo,
    MoveChatHostParams, MoveChatHostResult, Thread, VaultAccount, VaultProvider, VaultStatus,
};

use crate::Client;
use crate::error::{ClientError, Result};

const CLOUD_HOME: &str = "/home/user";

enum Failure {
    Missing(ClientError),
    Error(ClientError),
}

impl Failure {
    fn into_error(self) -> ClientError {
        match self {
            Failure::Missing(error) | Failure::Error(error) => error,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudRepoRef {
    pub full_name: String,
    pub clone_url: String,
    pub default_branch: String,
}

impl From<&GithubRepo> for CloudRepoRef {
    fn from(repo: &GithubRepo) -> Self {
        Self {
            full_name: repo.full_name.clone(),
            clone_url: repo.clone_url.clone(),
            default_branch: repo.default_branch.clone(),
        }
    }
}

impl Client {
    pub async fn cloud_status(&self) -> Result<CloudStatus> {
        if self.inner.is_demo() {
            return Ok(demo::status());
        }
        match self
            .cloud_call::<CloudStatus>(reqwest::Method::GET, &["cloud"], &[], None, "Cloud status")
            .await
        {
            Ok(status) => Ok(status),
            Err(Failure::Missing(_)) => Ok(CloudStatus::default()),
            Err(Failure::Error(error)) => Err(error),
        }
    }

    pub async fn cloud_enable(&self) -> Result<CloudStatus> {
        if self.inner.is_demo() {
            return Ok(demo::status());
        }
        self.cloud_call::<CloudStatus>(
            reqwest::Method::POST,
            &["cloud", "enable"],
            &[],
            Some(serde_json::json!({})),
            "Turn on Cloud",
        )
        .await
        .map_err(Failure::into_error)
    }

    pub async fn cloud_device_id(&self) -> Result<String> {
        let mut status = self.cloud_status().await?;
        if !status.available {
            return Err(ClientError::Unsupported(
                "Cloud isn't available for this account.".into(),
            ));
        }
        if status.state == CloudState::Off || status.device_id.is_none() {
            status = self.cloud_enable().await?;
        }
        status
            .device_id
            .ok_or_else(|| ClientError::HostError("Cloud is still being set up.".into()))
    }

    pub async fn cloud_sessions(&self) -> Result<CloudSessions> {
        if self.inner.is_demo() {
            return Ok(CloudSessions {
                sessions: Vec::new(),
                available: true,
            });
        }
        match self
            .cloud_call::<CloudSessions>(
                reqwest::Method::GET,
                &["cloud", "sessions"],
                &[],
                None,
                "Cloud sessions",
            )
            .await
        {
            Ok(sessions) => {
                self.inner.note_cloud_sessions(&sessions);
                Ok(CloudSessions {
                    available: true,
                    ..sessions
                })
            }
            Err(Failure::Missing(_)) => Ok(CloudSessions::default()),
            Err(Failure::Error(error)) => Err(error),
        }
    }

    pub async fn cloud_session_action(&self, thread_id: &str, wake: bool) -> Result<CloudSession> {
        if self.inner.is_demo() {
            return Err(ClientError::Unsupported(
                "No Cloud machines in the demo.".into(),
            ));
        }
        let action = if wake { "wake" } else { "sleep" };
        self.cloud_call::<CloudSession>(
            reqwest::Method::POST,
            &["cloud", "sessions", thread_id, action],
            &[],
            Some(serde_json::json!({})),
            if wake {
                "Wake the Cloud agent"
            } else {
                "Put the Cloud agent to sleep"
            },
        )
        .await
        .map_err(Failure::into_error)
    }

    pub async fn cloud_delete_session(&self, thread_id: &str) -> Result<CloudSession> {
        if self.inner.is_demo() {
            return Err(ClientError::Unsupported(
                "No Cloud machines in the demo.".into(),
            ));
        }
        self.cloud_call::<CloudSession>(
            reqwest::Method::DELETE,
            &["cloud", "sessions", thread_id],
            &[],
            None,
            "Delete the Cloud agent",
        )
        .await
        .map_err(Failure::into_error)
    }

    pub async fn move_chat_host(&self, params: &MoveChatHostParams) -> Result<MoveChatHostResult> {
        if self.inner.is_demo() {
            return Err(ClientError::Unsupported(
                "Moving chats between machines isn't available in the demo.".into(),
            ));
        }
        let thread = self
            .inner
            .workspace
            .thread(&params.chat_id)
            .ok_or_else(|| ClientError::NotFound(params.chat_id.clone()))?;
        let orchestrator = if pacific_proto::is_cloud_device(&thread.device_id, "") {
            if params.target == "cloud" || pacific_proto::is_cloud_device(&params.target, "") {
                return Err(ClientError::InvalidArgument(
                    "Choose a non-Cloud device to move a Cloud chat to.".into(),
                ));
            }
            if params.target == "local" {
                self.inner.config.device_id.as_str()
            } else {
                params.target.as_str()
            }
        } else {
            thread.device_id.as_str()
        };
        let payload = serde_json::to_value(params)
            .map_err(|e| ClientError::Internal(format!("serialize MoveChatHostParams: {e}")))?;
        let reply = self
            .inner
            .host_rpc(orchestrator, pacific_rpc::methods::MOVE_CHAT_HOST, payload)
            .await?;
        serde_json::from_value(reply).map_err(|e| {
            ClientError::HostError(format!("Move chat: unexpected reply ({e})"))
        })
    }

    pub async fn keep_awake(&self, chat_id: &str, hours: f64) -> Result<CloudSession> {
        if self.inner.is_demo() {
            return Err(ClientError::Unsupported(
                "No Cloud machines in the demo.".into(),
            ));
        }
        self.cloud_call::<CloudSession>(
            reqwest::Method::POST,
            &["cloud", "sessions", chat_id, "keep-awake"],
            &[],
            Some(serde_json::json!({ "hours": hours })),
            "Keep the Cloud machine awake",
        )
        .await
        .map_err(Failure::into_error)
    }

    pub async fn cloud_snapshots(&self) -> Result<CloudSnapshots> {
        if self.inner.is_demo() {
            return Ok(CloudSnapshots {
                snapshots: Vec::new(),
                available: true,
            });
        }
        match self
            .cloud_call::<CloudSnapshots>(
                reqwest::Method::GET,
                &["cloud", "snapshots"],
                &[],
                None,
                "Project snapshots",
            )
            .await
        {
            Ok(snaps) => Ok(CloudSnapshots {
                available: true,
                ..snaps
            }),
            Err(Failure::Missing(_)) => Ok(CloudSnapshots::default()),
            Err(Failure::Error(error)) => Err(error),
        }
    }

    pub async fn rebuild_snapshot(&self, repo: &str, branch: &str) -> Result<CloudSnapshotInfo> {
        if self.inner.is_demo() {
            return Err(ClientError::Unsupported(
                "Project snapshots aren't available in the demo.".into(),
            ));
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum RebuildReply {
            Wrapped { snapshot: CloudSnapshotInfo },
            Direct(CloudSnapshotInfo),
        }
        self.cloud_call::<RebuildReply>(
            reqwest::Method::POST,
            &["cloud", "snapshots", "rebuild"],
            &[],
            Some(serde_json::json!({
                "repo": { "fullName": repo },
                "branch": branch,
            })),
            "Rebuild project snapshot",
        )
        .await
        .map(|reply| match reply {
            RebuildReply::Wrapped { snapshot } | RebuildReply::Direct(snapshot) => snapshot,
        })
        .map_err(Failure::into_error)
    }

    pub(crate) fn delete_cloud_machines(&self, thread_ids: Vec<String>) {
        if thread_ids.is_empty() || self.inner.is_demo() {
            return;
        }
        let client = self.clone();
        crate::runtime::handle().spawn(async move {
            for thread_id in thread_ids {
                if let Err(err) = client.cloud_delete_session(&thread_id).await {
                    tracing::warn!(thread = %thread_id, error = %err, "Cloud machine not deleted");
                }
            }
        });
    }

    pub async fn github_repos(&self, query: Option<&str>) -> Result<Vec<GithubRepo>> {
        if self.inner.is_demo() {
            return Ok(demo::repos(query));
        }
        #[derive(Deserialize)]
        struct Repos {
            #[serde(default)]
            repos: Vec<GithubRepo>,
        }
        let query: Vec<(&str, &str)> = query
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(|q| ("q", q))
            .into_iter()
            .collect();
        match self
            .cloud_call::<Repos>(
                reqwest::Method::GET,
                &["vault", "github", "repos"],
                &query,
                None,
                "GitHub repositories",
            )
            .await
        {
            Ok(repos) => {
                let mut cache = crate::lock(&self.inner.cloud_repos);
                for repo in &repos.repos {
                    cache.insert(repo.full_name.to_ascii_lowercase(), CloudRepoRef::from(repo));
                }
                drop(cache);
                Ok(repos.repos)
            }
            Err(Failure::Missing(_)) => Ok(Vec::new()),
            Err(Failure::Error(error)) => Err(error),
        }
    }

    pub async fn github_branches(&self, repo: &str) -> Result<Vec<String>> {
        if self.inner.is_demo() {
            return Ok(vec!["main".into(), "develop".into()]);
        }
        #[derive(Deserialize)]
        struct Branches {
            #[serde(default)]
            branches: Vec<String>,
        }
        self.cloud_call::<Branches>(
            reqwest::Method::GET,
            &["vault", "github", "branches"],
            &[("repo", repo)],
            None,
            "GitHub branches",
        )
        .await
        .map(|b| b.branches)
        .map_err(Failure::into_error)
    }

    pub async fn github_connect_start(&self) -> Result<GithubDeviceFlow> {
        if self.inner.is_demo() {
            return Ok(GithubDeviceFlow {
                flow_id: "demo".into(),
                user_code: "ZRN-4821".into(),
                verification_uri: "https://github.com/login/device".into(),
                interval_secs: 5,
                expires_at: crate::now_ms() + 15 * 60 * 1000,
            });
        }
        let device = self.cloud_device_id().await?;
        self.cloud_call::<GithubDeviceFlow>(
            reqwest::Method::POST,
            &["vault", "github", "device"],
            &[],
            Some(serde_json::json!({ "authorizedDevices": [device] })),
            "Connect GitHub",
        )
        .await
        .map_err(Failure::into_error)
    }

    pub async fn github_connect_poll(&self, flow_id: &str) -> Result<GithubConnectProgress> {
        if self.inner.is_demo() {
            return Ok(GithubConnectProgress {
                state: pacific_proto::GithubConnectState::Connected,
                account: Some("octocat".into()),
                already_connected: false,
                error: None,
            });
        }
        self.cloud_call::<GithubConnectProgress>(
            reqwest::Method::POST,
            &["vault", "github", "device", flow_id],
            &[],
            Some(serde_json::json!({})),
            "Connect GitHub",
        )
        .await
        .map_err(Failure::into_error)
    }

    pub async fn vault_status(&self) -> Result<VaultStatus> {
        if self.inner.is_demo() {
            return Ok(demo::vault());
        }
        match self
            .cloud_call::<VaultStatus>(reqwest::Method::GET, &["vault"], &[], None, "Vault status")
            .await
        {
            Ok(status) => Ok(VaultStatus {
                available: true,
                ..status
            }),
            Err(Failure::Missing(_)) => Ok(VaultStatus::default()),
            Err(Failure::Error(error)) => Err(error),
        }
    }

    pub async fn vault_accounts(&self, provider: VaultProvider) -> Result<Vec<VaultAccount>> {
        if self.inner.is_demo() {
            return Ok(demo::accounts(provider));
        }
        self.account_list(
            reqwest::Method::GET,
            &["vault", "accounts", provider.as_str()],
            None,
            "Cloud accounts",
        )
        .await
    }

    pub async fn vault_activate(
        &self,
        provider: VaultProvider,
        slot: Option<&str>,
    ) -> Result<Vec<VaultAccount>> {
        if self.inner.is_demo() {
            return Ok(demo::accounts(provider));
        }
        self.account_list(
            reqwest::Method::POST,
            &["vault", "accounts", provider.as_str(), "active"],
            Some(serde_json::json!({ "slot": slot })),
            "Switch the Cloud account",
        )
        .await
    }

    pub async fn vault_usage(
        &self,
        provider: VaultProvider,
        slot: &str,
    ) -> Result<Option<(Vec<pacific_proto::AgentUsageWindow>, Option<String>)>> {
        let harness = match provider {
            VaultProvider::Claude => pacific_proto::HarnessId::ClaudeCode,
            VaultProvider::Codex => pacific_proto::HarnessId::Codex,
            VaultProvider::Antigravity => pacific_proto::HarnessId::Antigravity,
            _ => return Ok(None),
        };
        if self.inner.is_demo() {
            let window = |label: &str, used: f32, hours: i64| pacific_proto::AgentUsageWindow {
                label: label.into(),
                used_fraction: used,
                resets_at: Some(Utc::now() + chrono::Duration::hours(hours)),
            };
            return Ok(Some((
                vec![window("Session", 0.52, 2), window("Week", 0.27, 80)],
                None,
            )));
        }
        #[derive(Deserialize)]
        struct Usage {
            body: serde_json::Value,
        }
        let usage = self
            .cloud_call::<Usage>(
                reqwest::Method::GET,
                &["vault", "accounts", provider.as_str(), slot, "usage"],
                &[],
                None,
                "Cloud account usage",
            )
            .await
            .map_err(Failure::into_error)?;
        Ok(pacific_proto::plan_usage::from_reply(harness, &usage.body))
    }

    pub async fn vault_forget(
        &self,
        provider: VaultProvider,
        slot: &str,
    ) -> Result<Vec<VaultAccount>> {
        if self.inner.is_demo() {
            return Ok(Vec::new());
        }
        self.account_list(
            reqwest::Method::DELETE,
            &["vault", "accounts", provider.as_str(), slot],
            None,
            "Remove the Cloud account",
        )
        .await
    }

    pub async fn vault_put_api_key(&self, provider: VaultProvider, key: &str) -> Result<()> {
        if !provider.is_api_key() {
            return Err(ClientError::InvalidArgument(format!(
                "{} isn't an API key provider",
                provider.as_str()
            )));
        }
        let key = key.trim();
        if key.is_empty() {
            return Err(ClientError::InvalidArgument(
                "Paste an API key first.".into(),
            ));
        }
        if key.chars().any(char::is_whitespace) {
            return Err(ClientError::InvalidArgument(
                "That doesn't look like an API key (it contains spaces).".into(),
            ));
        }
        if self.inner.is_demo() {
            return Ok(());
        }
        self.put_credential(provider, serde_json::json!({ "key": key }), None)
            .await
    }

    pub(crate) async fn put_credential(
        &self,
        provider: VaultProvider,
        material: serde_json::Value,
        profile: Option<pacific_proto::VaultAccountProfile>,
    ) -> Result<()> {
        let device = self.cloud_device_id().await?;
        let mut body = serde_json::json!({
            "material": material,
            "authorizedDevices": [device],
        });
        if let Some(profile) = profile {
            body["profile"] = serde_json::to_value(profile).unwrap_or_default();
        }
        self.cloud_call::<VaultStatus>(
            reqwest::Method::PUT,
            &["vault", "credentials", provider.as_str()],
            &[],
            Some(body),
            "Save the sign-in",
        )
        .await
        .map(drop)
        .map_err(Failure::into_error)
    }

    pub async fn billing_status(&self) -> Result<BillingStatus> {
        if self.inner.is_demo() {
            return Ok(demo::billing());
        }
        match self
            .cloud_call::<BillingStatus>(
                reqwest::Method::GET,
                &["cloud", "billing"],
                &[],
                None,
                "Billing",
            )
            .await
        {
            Ok(status) => Ok(status),
            Err(Failure::Missing(_)) => Ok(BillingStatus::default()),
            Err(Failure::Error(error)) => Err(error),
        }
    }

    pub async fn billing_checkout(
        &self,
        kind: &str,
        plan: Option<&str>,
        packs: Option<u32>,
    ) -> Result<String> {
        let mut body = serde_json::json!({ "kind": kind });
        if let Some(plan) = plan {
            body["plan"] = plan.into();
        }
        if let Some(packs) = packs {
            body["packs"] = packs.into();
        }
        self.billing_link(&["cloud", "billing", "checkout"], body)
            .await
    }

    pub async fn billing_portal(&self) -> Result<String> {
        self.billing_link(&["cloud", "billing", "portal"], serde_json::json!({}))
            .await
    }

    async fn billing_link(&self, segments: &[&str], body: serde_json::Value) -> Result<String> {
        if self.inner.is_demo() {
            return Err(ClientError::Unsupported("No billing in the demo.".into()));
        }
        self.cloud_call::<BillingLink>(reqwest::Method::POST, segments, &[], Some(body), "Billing")
            .await
            .map(|link| link.url)
            .map_err(Failure::into_error)
    }

    pub async fn create_cloud_project(&self, repo_full_name: &str) -> Result<String> {
        let device = if self.inner.is_demo() {
            demo::CLOUD_DEVICE.to_owned()
        } else {
            self.cloud_device_id().await?
        };
        let (state, _) = self.inner.workspace.state();
        if let Some(existing) = state.spaces.iter().find(|space| {
            space.device_id == device
                && space
                    .github_repo
                    .as_deref()
                    .is_some_and(|own| own.eq_ignore_ascii_case(repo_full_name))
        }) {
            return Ok(existing.id.clone());
        }
        let name = repo_full_name
            .rsplit('/')
            .next()
            .unwrap_or(repo_full_name)
            .to_owned();
        let space = pacific_proto::Space {
            id: crate::new_id(),
            device_id: device,
            path: format!("{CLOUD_HOME}/{name}"),
            name: None,
            git_detected: true,
            git_checked_at: Some(Utc::now()),
            checkout_id: None,
            repository_id: Some(pacific_proto::view::cloud_repository_id(
                &state.spaces,
                repo_full_name,
            )),
            github_repo: Some(repo_full_name.to_owned()),
            icon: None,
            created_at: Utc::now(),
        };
        let id = space.id.clone();
        self.inner.registry_write(|doc| doc.upsert_space(&space))?;
        Ok(id)
    }

    pub async fn cloud_repo_for_project(&self, space_id: &str) -> Result<Option<CloudRepoRef>> {
        let (state, _) = self.inner.workspace.state();
        let Some(name) = state
            .spaces
            .iter()
            .find(|s| s.id == space_id)
            .and_then(|s| s.github_repo.clone())
        else {
            return Ok(None);
        };
        if let Some(repo) = crate::lock(&self.inner.cloud_repos).get(&name.to_ascii_lowercase()) {
            return Ok(Some(repo.clone()));
        }
        Ok(self
            .github_repos(Some(&name))
            .await?
            .iter()
            .find(|repo| repo.full_name.eq_ignore_ascii_case(&name))
            .map(CloudRepoRef::from))
    }

    /// Start a dedicated Cloud session for a GitHub project.
    pub async fn create_cloud_session(
        &self,
        space_id: &str,
        config: Option<pacific_proto::ThreadConfig>,
        branch: Option<String>,
        title: Option<String>,
    ) -> Result<String> {
        self.create_cloud_thread(Some(space_id), config, branch, title, None, false).await
    }

    /// Start an opening Space coordinator on its own machine. Omit the project
    /// for a private home directory without a repository checkout.
    pub async fn create_cloud_space(
        &self,
        space_id: Option<&str>,
        config: Option<pacific_proto::ThreadConfig>,
        title: &str,
        goal: Option<String>,
    ) -> Result<String> {
        let title: String = title.trim().chars().take(200).collect();
        if title.is_empty() {
            return Err(ClientError::InvalidArgument("a space needs a name".into()));
        }
        let goal = goal.map(|s| s.trim().chars().take(pacific_proto::THREAD_GOAL_MAX_CHARS).collect::<String>())
            .filter(|s| !s.is_empty());
        self.create_cloud_thread(space_id, config, None, Some(title), goal, true).await
    }

    pub(crate) async fn create_cloud_thread(
        &self,
        space_id: Option<&str>,
        config: Option<pacific_proto::ThreadConfig>,
        branch: Option<String>,
        title: Option<String>,
        goal: Option<String>,
        coordinator: bool,
    ) -> Result<String> {
        let thread_id = crate::new_id();
        let mut body = serde_json::json!({ "chatId": thread_id });
        let mut branch = branch;
        let mut cwd = CLOUD_HOME.to_owned();
        if let Some(id) = space_id {
            let repo = self.cloud_repo_for_project(id).await?.ok_or_else(|| {
                ClientError::Unsupported("Cloud can't reach this project's repository.".into())
            })?;
            if let Some(name) = repo.full_name.rsplit('/').next() {
                cwd = format!("{CLOUD_HOME}/{name}");
            }
            body["spaceId"] = id.into();
            body["repo"] = serde_json::json!({
                "fullName": repo.full_name,
                "cloneUrl": repo.clone_url,
                "defaultBranch": repo.default_branch,
            });
            if let Some(base) = &branch {
                body["branch"] = base.clone().into();
            } else {
                branch = Some(repo.default_branch);
            }
        } else {
            body["projectless"] = true.into();
            branch = None;
        }
        let session = self.start_cloud_machine(body).await?;
        let thread = Thread {
            id: thread_id.clone(),
            device_id: session.device_id,
            title: title.filter(|t| !t.trim().is_empty()),
            archived: false,
            cwd: session.path.or(Some(cwd)),
            branch,
            checkout_id: None,
            source_context: None,
            config,
            last_message_preview: None,
            last_message_at: None,
            created_at: Utc::now(),
            harness_session_id: None,
            harness_session_harness: None,
            harness_session_cwd: None,
            space_id: space_id.map(str::to_owned),
            last_seen_at: None,
            room_gen: Some(2),
            parent_thread_id: None,
            child_kind: None,
            sleep: None,
            host_epoch: 0,
            dormant_cloud_device_id: None,
            role: coordinator.then_some(pacific_proto::ThreadRole::Coordinator),
            goal,
            coordinator_id: None,
            archived_at: None,
            artifacts: Vec::new(),
            opening: coordinator,
            root_chat_id: None,
            depth: 0,
            tree_path: None,
            isolation: Some(pacific_proto::ThreadIsolation::Cloud),
            stacked_on: None,
            labels: Vec::new(),
        };
        self.inner.registry_write(|doc| doc.upsert_thread(&thread))?;
        Ok(thread_id)
    }

    pub(crate) async fn start_cloud_machine(&self, body: serde_json::Value) -> Result<CloudSession> {
        if self.inner.is_demo() {
            let name = body["repo"]["fullName"].as_str().and_then(|s| s.rsplit('/').next());
            return Ok(CloudSession {
                device_id: format!("cloud-demo-{}", crate::new_id()),
                path: Some(name.map_or_else(|| CLOUD_HOME.to_owned(), |n| format!("{CLOUD_HOME}/{n}"))),
                ..Default::default()
            });
        }
        self.cloud_call(
            reqwest::Method::POST, &["cloud", "sessions"], &[], Some(body), "Start a Cloud session",
        ).await.map_err(Failure::into_error)
    }

    pub async fn cloud_models(&self, harness: &str) -> Vec<crate::catalog::ModelInfo> {
        const CLOUD_CATALOG: &str = "cloud";
        #[derive(Deserialize)]
        struct Models {
            #[serde(default)]
            models: std::collections::HashMap<String, Vec<crate::catalog::ModelInfo>>,
        }
        let cache = crate::catalog::DiskCatalog::new(&self.inner.config.data_dir);
        if let Ok(reply) = self
            .cloud_call::<Models>(
                reqwest::Method::GET,
                &["cloud", "models"],
                &[],
                None,
                "Read Cloud's models",
            )
            .await
        {
            for (agent, list) in reply.models {
                if !list.is_empty() {
                    let list = crate::catalog::normalize_models(&agent, list);
                    cache.put_models(CLOUD_CATALOG, &agent, &list);
                }
            }
            self.inner.recompute_workspace();
        }
        match cache.models(CLOUD_CATALOG, harness) {
            Some(list) => {
                crate::catalog::learn_labels(harness, &list);
                list
            }
            None => crate::catalog::fallback_models(harness),
        }
    }

    async fn account_list(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        body: Option<serde_json::Value>,
        what: &str,
    ) -> Result<Vec<VaultAccount>> {
        #[derive(Deserialize)]
        struct AccountList {
            #[serde(default)]
            accounts: Vec<VaultAccount>,
        }
        self.cloud_call::<AccountList>(method, segments, &[], body, what)
            .await
            .map(|list| list.accounts)
            .map_err(Failure::into_error)
    }

    pub async fn drive_call(&self, action: &str, body: serde_json::Value) -> Result<serde_json::Value> {
        self.workspace_call(pacific_proto::workspace_services::Service::Drive, action, body).await
    }

    pub async fn automation_call(&self, action: &str, body: serde_json::Value) -> Result<serde_json::Value> {
        self.workspace_call(pacific_proto::workspace_services::Service::Automations, action, body).await
    }

    async fn workspace_call(
        &self,
        service: pacific_proto::workspace_services::Service,
        action: &str,
        body: serde_json::Value,
    ) -> Result<serde_json::Value> {
        if !service.accepts(action) || !body.is_object() {
            return Err(ClientError::InvalidArgument(format!("Invalid {} request", service.root())));
        }
        let result: serde_json::Value = self.cloud_call(
            reqwest::Method::POST,
            &[service.root(), action],
            &[],
            Some(body),
            service.root(),
        ).await.map_err(Failure::into_error)?;
        if !result.is_object() {
            return Err(ClientError::HostError("Unexpected reply from Pacific's servers.".into()));
        }
        Ok(result)
    }

    async fn cloud_call<T: DeserializeOwned>(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        query: &[(&str, &str)],
        body: Option<serde_json::Value>,
        what: &str,
    ) -> std::result::Result<T, Failure> {
        let live = self.inner.live().ok_or_else(|| {
            Failure::Error(ClientError::Unsupported("Cloud needs an account.".into()))
        })?;
        let mut url = reqwest::Url::parse(&live.edge)
            .map_err(|e| Failure::Error(ClientError::Internal(format!("invalid edge url: {e}"))))?;
        {
            let mut path = url
                .path_segments_mut()
                .map_err(|_| Failure::Error(ClientError::Internal("invalid edge url".into())))?;
            path.pop_if_empty();
            let (root, rest) = segments.split_first().expect("a route root");
            path.push(root);
            path.push(self.inner.credentials.org_id());
            path.extend(rest);
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let is_read = method == reqwest::Method::GET;
        let token = self.inner.tokens.bearer().await.map_err(Failure::Error)?;
        let mut request = crate::auth::http()
            .request(method, url)
            .bearer_auth(token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|e| {
            Failure::Error(ClientError::Network(format!(
                "Couldn't reach Pacific's servers: {e}"
            )))
        })?;
        let status = response.status().as_u16();
        let bytes = response.bytes().await.map_err(|e| {
            Failure::Error(ClientError::Network(format!(
                "{what}: the reply was cut off: {e}"
            )))
        })?;
        if !(200..300).contains(&status) {
            let error = edge_error(status, &bytes, what);
            let status_read = segments == ["cloud"];
            return Err(if is_read && (matches!(status, 404 | 501) || (status == 503 && !status_read)) {
                Failure::Missing(error)
            } else {
                Failure::Error(error)
            });
        }
        serde_json::from_slice(&bytes).map_err(|e| {
            Failure::Error(ClientError::HostError(format!(
                "{what}: unexpected reply from Pacific's servers ({e})"
            )))
        })
    }
}

fn edge_error(status: u16, body: &[u8], what: &str) -> ClientError {
    #[derive(Deserialize)]
    struct EdgeErrorBody {
        #[serde(default)]
        error: Option<String>,
        #[serde(default)]
        message: Option<String>,
    }
    let parsed = serde_json::from_slice::<EdgeErrorBody>(body).ok();
    let message = parsed
        .as_ref()
        .and_then(|b| b.message.as_deref())
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_owned);
    let code = parsed.and_then(|b| b.error);
    if matches!(what, "drive" | "automations") && status == 409 {
        let detail = message.as_deref().unwrap_or("This item changed. Refresh before saving again.");
        return ClientError::HostError(format!("409 {detail}"));
    }
    let text = message.unwrap_or_else(|| match (code.as_deref(), status) {
        (Some("needs_reconnect"), _) => {
            "The provider rejected the stored sign-in — sign in again.".into()
        }
        (Some("out_of_credits"), _) => "You're out of Cloud credits.".into(),
        (Some("upstream"), _) => "The provider didn't answer — try again in a moment.".into(),
        (_, 400) => format!("{what}: the request was rejected."),
        (_, 401) => "Your Pacific session expired — sign in again.".into(),
        (_, 402) => "You're out of Cloud credits.".into(),
        (_, 403) => "This account can't manage Cloud for this workspace.".into(),
        (_, 404) => format!("{what}: not found."),
        (_, 409) => "Cloud is busy with another change — try again in a moment.".into(),
        (_, 429) => "Too many requests — try again in a moment.".into(),
        (_, 501 | 503) => "Cloud isn't available on this Pacific server yet.".into(),
        (_, status) if status >= 500 => {
            format!("{what} failed on Pacific's servers ({status}) — try again.")
        }
        (_, status) => format!("{what} failed ({status})."),
    });
    match status {
        401 => ClientError::Auth(text),
        _ => ClientError::HostError(text),
    }
}

mod demo {
    use pacific_proto::{
        BillingCredits, BillingPack, BillingPlan, BillingStatus, BillingSubscription, CloudState,
        CloudStatus, GithubRepo, VaultAccount, VaultConnection, VaultConnectionStatus,
        VaultProvider, VaultStatus,
    };

    pub(super) const CLOUD_DEVICE: &str = "cloud-demo";

    pub(super) fn status() -> CloudStatus {
        CloudStatus {
            state: CloudState::Ready,
            device_id: Some(CLOUD_DEVICE.into()),
            available: true,
            credits: Some(41_250.0),
            max_awake_sessions: 3,
            ..Default::default()
        }
    }

    pub(super) fn repos(query: Option<&str>) -> Vec<GithubRepo> {
        let all = [
            ("acme/web", "Marketing site and docs", false, 6),
            ("acme/api", "The public API", true, 5),
            ("acme/mobile", "iOS and Android apps", true, 4),
            ("acme/infra", "Terraform and deploys", true, 3),
            ("octocat/dotfiles", "", false, 2),
        ];
        let needle = query.unwrap_or("").trim().to_lowercase();
        all.into_iter()
            .filter(|(name, ..)| name.contains(&needle))
            .map(|(name, description, private, pushed)| GithubRepo {
                full_name: name.into(),
                clone_url: format!("https://github.com/{name}.git"),
                default_branch: "main".into(),
                private,
                description: (!description.is_empty()).then(|| description.into()),
                pushed_at: pushed,
                ..Default::default()
            })
            .collect()
    }

    pub(super) fn vault() -> VaultStatus {
        let connection = |provider, account: &str| VaultConnection {
            provider,
            status: VaultConnectionStatus::Connected,
            authorized_devices: vec![CLOUD_DEVICE.into()],
            account: Some(account.into()),
            updated_at: 0,
            accounts: 1,
            has_active: true,
        };
        VaultStatus {
            connections: vec![
                connection(VaultProvider::Github, "octocat"),
                connection(VaultProvider::Claude, "you@example.com"),
            ],
            devices: Vec::new(),
            available: true,
            github_install_url: Some("https://github.com/apps/pacific/installations/new".into()),
        }
    }

    pub(super) fn accounts(provider: VaultProvider) -> Vec<VaultAccount> {
        match provider {
            VaultProvider::Claude => vec![VaultAccount {
                slot: "demo-claude".into(),
                status: VaultConnectionStatus::Connected,
                active: true,
                kind: "oauth".into(),
                account: Some("you@example.com".into()),
                email: Some("you@example.com".into()),
                display_name: Some("You".into()),
                organization: None,
                plan: Some("Max 20×".into()),
                avatar_url: None,
                authorized_devices: vec![CLOUD_DEVICE.into()],
                created_at: 0,
                updated_at: 0,
            }],
            _ => Vec::new(),
        }
    }

    pub(super) fn billing() -> BillingStatus {
        let plan = |id: &str, name: &str, price: u32, credits: f64| BillingPlan {
            id: id.into(),
            name: name.into(),
            price_cents: price,
            monthly_credits: credits,
        };
        BillingStatus {
            available: true,
            plan: Some(BillingSubscription {
                plan: plan("base", "Base", 2000, 45_000.0),
                status: "active".into(),
                period_end: crate::now_ms() + 12 * 24 * 3600 * 1000,
                cancel_at_period_end: false,
            }),
            credits: BillingCredits {
                monthly: 33_250.0,
                monthly_total: 45_000.0,
                monthly_ends_at: Some(crate::now_ms() + 12 * 24 * 3600 * 1000),
                extra: 8_000.0,
                total: 41_250.0,
            },
            plans: vec![
                plan("base", "Base", 2000, 45_000.0),
                plan("pro", "Pro", 5000, 112_500.0),
                plan("max", "Max", 20000, 450_000.0),
            ],
            pack: BillingPack {
                price_cents: 1000,
                credits: 12_000.0,
            },
            has_customer: true,
            unlimited: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_errors_read_as_actions() {
        assert_eq!(
            edge_error(409, br#"{"message":"File changed"}"#, "drive"),
            ClientError::HostError("409 File changed".into())
        );
        let body = br#"{"error":"out_of_credits"}"#;
        assert_eq!(
            edge_error(402, body, "Start a Cloud session"),
            ClientError::HostError("You're out of Cloud credits.".into())
        );
        let body = br#"{"message":"Install the app on acme/api."}"#;
        assert_eq!(
            edge_error(400, body, "x"),
            ClientError::HostError("Install the app on acme/api.".into())
        );
        assert!(matches!(edge_error(401, b"", "x"), ClientError::Auth(_)));
    }

    #[test]
    fn demo_repos_filter_by_name() {
        assert_eq!(demo::repos(Some("api")).len(), 1);
        assert_eq!(demo::repos(None).len(), 5);
    }
}
