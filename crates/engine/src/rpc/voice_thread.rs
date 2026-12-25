use super::*;
use pacific_proto::voice::{ORCHESTRATOR_THREAD_PREFIX, ORCHESTRATOR_THREAD_TITLE, VoiceRejection};
use pacific_proto::{Thread, SessionStatus};

pub(super) const ROTATE_AFTER: usize = 1000;

fn current<'a>(threads: &'a [Thread], device: &str) -> Option<&'a Thread> {
    threads
        .iter()
        .filter(|c| {
            pacific_proto::voice::is_orchestrator_thread(&c.id) && c.device_id == device && !c.archived
        })
        .max_by_key(|c| c.created_at)
}

impl EngineRpc {
    pub(super) async fn voice_thread(&self, config: ThreadConfig) -> Result<String, VoiceRejection> {
        let device = self.engine_info.device_id.clone();
        let threads = self
            .workspace
            .read_threads()
            .map_err(|_| VoiceRejection::Protocol)?;
        let thread = current(&threads, &device).cloned();
        let Some(thread) = thread else {
            return self.new_voice_thread(config, None);
        };
        if self
            .sessions
            .session_status(&thread.id)
            .is_some_and(|s| s.status == SessionStatus::AwaitingInput)
        {
            let _ = self.sessions.interrupt(&thread.id).await;
        }
        if self.sessions.turn_in_flight(&thread.id) {
            return Ok(thread.id);
        }
        let entries = self
            .doc_host
            .open(&thread.id)
            .map_err(|_| VoiceRejection::Protocol)?
            .doc()
            .read_entries()
            .map_err(|_| VoiceRejection::Protocol)?
            .len();
        if entries > 0 {
            self.prune_superseded(&threads, &thread).await;
        }
        if entries < ROTATE_AFTER {
            if thread.config.as_ref() != Some(&config) {
                let _ = self.sessions.interrupt(&thread.id).await;
                self.workspace
                    .set_thread_config(&thread.id, &config)
                    .map_err(|_| VoiceRejection::Protocol)?;
            }
            return Ok(thread.id);
        }
        let _ = self.sessions.interrupt(&thread.id).await;
        let kept = self
            .workspace
            .thread_harness_session(&thread.id)
            .filter(|stored| !stored.session_id.is_empty());
        self.new_voice_thread(config, kept)
    }

    async fn prune_superseded(&self, threads: &[Thread], current: &Thread) {
        let Some(kept) = current
            .harness_session_id
            .as_deref()
            .filter(|t| !t.is_empty())
        else {
            return;
        };
        for old in threads.iter().filter(|c| {
            c.id != current.id
                && c.device_id == current.device_id
                && pacific_proto::voice::is_orchestrator_thread(&c.id)
                && c.harness_session_id.as_deref() == Some(kept)
        }) {
            if self.sessions.turn_in_flight(&old.id) {
                continue;
            }
            let _ = self.sessions.interrupt(&old.id).await;
            let _ = self.workspace.delete_thread(&old.id);
            self.doc_host.purge_thread(&old.id);
        }
    }

    fn new_voice_thread(
        &self,
        config: ThreadConfig,
        kept: Option<crate::workspace_host::StoredHarnessSession>,
    ) -> Result<String, VoiceRejection> {
        let thread = format!("{ORCHESTRATOR_THREAD_PREFIX}{}", uuid::Uuid::new_v4());
        self.workspace
            .create_thread(
                &thread,
                None,
                Some(&self.engine_info.device_id),
                Some(config),
                None,
            )
            .map_err(|_| VoiceRejection::Protocol)?;
        self.workspace
            .rename_thread(&thread, ORCHESTRATOR_THREAD_TITLE)
            .map_err(|_| VoiceRejection::Protocol)?;
        if let Some(kept) = kept {
            self.workspace.set_thread_harness_session(
                &thread,
                &kept.session_id,
                kept.cwd.as_deref().unwrap_or(""),
                kept.harness,
            );
        }
        Ok(thread)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(model: &str) -> ThreadConfig {
        serde_json::from_value(serde_json::json!({
            "harness": "codex", "model": model, "sandbox": "workspace-write"
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn calls_reuse_the_hosts_thread_and_rotate_a_long_transcript_keeping_the_thread() {
        let temp = tempfile::tempdir().unwrap();
        let core = crate::EngineCore::assemble_with_profile(
            crate::EngineProfile::local(temp.path()).unwrap(),
            std::sync::Arc::new(HarnessRegistry::new()),
            HarnessId::Codex,
            None,
        )
        .unwrap();
        let rpc = core.rpc_service();
        let foreign = format!("{ORCHESTRATOR_THREAD_PREFIX}foreign");
        core.workspace
            .create_thread(&foreign, None, Some("other-device"), None, None)
            .unwrap();

        let first = rpc.voice_thread(config("a")).await.unwrap();
        assert_ne!(first, foreign);
        let row = core.workspace.thread(&first).unwrap().unwrap();
        assert_eq!(row.title.as_deref(), Some(ORCHESTRATOR_THREAD_TITLE));
        assert_eq!(row.device_id, core.device_id);

        assert_eq!(rpc.voice_thread(config("b")).await.unwrap(), first);
        let row = core.workspace.thread(&first).unwrap().unwrap();
        assert_eq!(row.config, Some(config("b")));

        core.workspace
            .set_thread_harness_session(&first, "codex-thread", "/home/me", Some(HarnessId::Codex));
        let doc = core.doc_host.open(&first).unwrap();
        for i in 0..ROTATE_AFTER {
            doc.write_user_message(&format!("m{i}"), "hi", i as i64)
                .unwrap();
        }
        let inherited = Some(crate::workspace_host::StoredHarnessSession {
            session_id: "codex-thread".into(),
            cwd: Some("/home/me".into()),
            harness: Some(HarnessId::Codex),
        });
        let next = rpc.voice_thread(config("b")).await.unwrap();
        assert_ne!(next, first);
        assert_eq!(core.workspace.thread_harness_session(&next), inherited);

        core.workspace.delete_thread(&next).unwrap();
        core.doc_host.purge_thread(&next);
        let retry = rpc.voice_thread(config("b")).await.unwrap();
        assert!(retry != first && retry != next);
        assert_eq!(core.workspace.thread_harness_session(&retry), inherited);

        assert_eq!(rpc.voice_thread(config("b")).await.unwrap(), retry);
        assert!(core.workspace.thread(&first).unwrap().is_some());
        core.doc_host
            .open(&retry)
            .unwrap()
            .write_user_message("hello", "hi", 0)
            .unwrap();
        assert_eq!(rpc.voice_thread(config("b")).await.unwrap(), retry);
        assert!(core.workspace.thread(&first).unwrap().is_none());
        assert!(core.workspace.thread(&foreign).unwrap().is_some());
        core.sessions.shutdown().await;
    }
}
