use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use pacific_doc::SessionCommandPayload;
use pacific_proto::{AgentAccount, AgentAccountsSnapshot, Thread, ThreadConfig, HarnessId, Model, Session, SessionStatus, UserInputAnswer};

use crate::agent_accounts::AgentAccounts;
use crate::plugins::agents::{AgentHost, Delivery, NewThread, Pin};
use crate::registry::HarnessRegistry;
use crate::sessions::SessionsEngine;
use crate::workspace_host::WorkspaceHost;

pub struct EngineAgentHost {
    pub accounts: AgentAccounts,
    pub registry: Arc<HarnessRegistry>,
    pub data_dir: PathBuf,
    pub workspace: WorkspaceHost,
    pub sessions: SessionsEngine,
    pub doc_host: crate::DocHost,
    pub default_harness: HarnessId,
}

impl AgentHost for EngineAgentHost {
    fn accounts(&self, force: bool) -> BoxFuture<'static, Result<AgentAccountsSnapshot, String>> {
        let accounts = self.accounts.clone();
        Box::pin(async move { accounts.list(force).await.map_err(|e| e.to_string()) })
    }

    fn activate(&self, harness: HarnessId, account: String) -> BoxFuture<'static, Result<AgentAccountsSnapshot, String>> {
        let (accounts, voice) = (self.accounts.clone(), self.sessions.voice_manager());
        Box::pin(async move {
            voice.retire();
            accounts.activate(harness, &account).await.map_err(|e| e.to_string())
        })
    }

    fn models(&self, harness: HarnessId) -> BoxFuture<'static, Result<Vec<Model>, String>> {
        let (registry, data_dir) = (self.registry.clone(), self.data_dir.clone());
        Box::pin(async move {
            let lease = Arc::new(registry.execution_lease(harness).await);
            let resolved = registry.resolve(harness).map_err(|e| e.to_string())?;
            crate::model_catalogs::list_with_lease(&data_dir, resolved, false, Some(lease))
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn threads(&self) -> Vec<Thread> {
        self.workspace.read_threads().unwrap_or_default()
    }

    fn sessions(&self) -> Vec<Session> {
        self.sessions.watch_sessions().borrow().clone()
    }

    fn set_thread_config(&self, thread: &str, config: ThreadConfig) -> Result<(), String> {
        self.sessions.voice_manager().retire_thread(thread);
        self.workspace.set_thread_config(thread, &config).map(drop).map_err(|e| e.to_string())
    }

    fn status(&self, thread: &str) -> Option<SessionStatus> {
        let here = self.sessions.watch_sessions().borrow().iter().find(|s| s.thread_id == thread).map(|s| s.status);
        here.or_else(|| {
            self.workspace
                .read_sessions()
                .ok()?
                .into_iter()
                .find(|s| s.thread_id == thread)
                .map(|s| s.status)
        })
    }

    fn deliver(&self, thread: &str, text: &str, attachments: Vec<String>, how: Delivery) -> Result<String, String> {
        let failed = |e: crate::EngineError| e.to_string();
        match how {
            Delivery::Queue => self.doc_host.queue_message_with_behavior(thread, text, attachments, true).map_err(failed),
            Delivery::Steer => {
                if !attachments.is_empty() {
                    return Err("A steer carries words only: queue a message with files".into());
                }
                let id = crate::new_id();
                let payload = SessionCommandPayload::Steer { prompt: text.to_owned(), message_id: Some(id.clone()) };
                self.doc_host.queue_command_with_transfers(thread, payload, Vec::new()).map_err(failed)?;
                Ok(id)
            }
            Delivery::Run => {
                let mut request = self
                    .doc_host
                    .request_from_thread_row(thread, text)
                    .ok_or_else(|| format!("There's no thread {thread}"))?;
                if request.cwd.is_empty() {
                    request.cwd = "~".into();
                }
                request.attachments = attachments;
                let id = crate::new_id();
                let payload = SessionCommandPayload::Run { request, message_id: id.clone() };
                self.doc_host.queue_command_with_transfers(thread, payload, Vec::new()).map_err(failed)?;
                Ok(id)
            }
        }
    }

    fn pin_mechanism(&self, account: &AgentAccount) -> Option<&'static str> {
        self.accounts.pin_mechanism(account)
    }

    fn pins(&self) -> Vec<Pin> {
        self.accounts
            .pins()
            .into_iter()
            .map(|p| Pin { thread: p.thread, harness: p.harness, account: p.account, since: p.since })
            .collect()
    }

    fn set_pin(&self, harness: HarnessId, thread: &str, account: Option<&str>) -> Result<(), String> {
        self.accounts.set_pin(harness, thread, account);
        Ok(())
    }

    fn create_thread(&self, new: &NewThread) -> Result<(), String> {
        if new.device.as_deref().is_some_and(|d| pacific_proto::is_cloud_device(d, "")) {
            return Err("A Cloud thread is started from the composer".into());
        }
        self.workspace
            .create_thread_hosted(
                &new.thread_id,
                new.project.as_deref(),
                new.device.as_deref(),
                None,
                Some(new.config.clone()),
                new.cwd.clone(),
                None,
                None,
            )
            .map_err(|e| e.to_string())
    }

    fn pending_input(&self, thread: &str) -> Result<Option<String>, String> {
        self.doc_host.pending_input(thread).map_err(|e| e.to_string())
    }

    fn answer(&self, thread: &str, request: &str, answers: Vec<UserInputAnswer>) -> Result<String, String> {
        let payload = SessionCommandPayload::RespondInput { request_id: request.to_owned(), answers };
        self.doc_host.queue_command_with_transfers(thread, payload, Vec::new()).map_err(|e| e.to_string())
    }

    fn mark_sent_by(&self, thread: &str, id: &str, by: serde_json::Value) {
        if let Err(error) = self.doc_host.mark_sent_by(thread, id, by) {
            tracing::warn!(%thread, %error, "plugins: who sent a message wasn't recorded");
        }
    }

    fn default_harness(&self) -> Option<HarnessId> {
        Some(self.default_harness)
    }
}
