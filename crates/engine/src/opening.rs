use std::collections::HashSet;
use std::time::Duration;

use pacific_doc::{SessionCommandPayload, SessionCommandStatus};
use pacific_proto::{Thread, delegation};

use crate::doc_host::DocHost;
use crate::sessions::SessionsEngine;
use crate::workspace_host::WorkspaceHost;

const RETRY: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub(crate) struct Opener {
    pub(crate) sessions: SessionsEngine,
    pub(crate) doc_host: DocHost,
    pub(crate) workspace: WorkspaceHost,
}

enum Next {
    Settled,
    Watch,
    Retry,
}

pub fn opening_id(space: &str) -> String {
    format!("opening-{space}")
}

impl Opener {
    pub(crate) fn spawn(self) {
        let host = self.doc_host.clone();
        host.spawn_worker(self.run());
    }

    async fn run(self) {
        let mut threads = self.workspace.watch_threads();
        let mut rows = self.sessions.watch_sessions();
        let mut begun: HashSet<String> = HashSet::new();
        loop {
            let waiting: Vec<Thread> = threads
                .borrow_and_update()
                .iter()
                .filter(|thread| {
                    thread.opening
                        && thread.is_coordinator()
                        && !thread.archived
                        && thread.device_id == self.doc_host.device_id()
                })
                .cloned()
                .collect();
            rows.borrow_and_update();
            let (mut watch, mut retry) = (false, false);
            for space in &waiting {
                match self.open(space, &mut begun).await {
                    Next::Settled => {
                        begun.remove(&space.id);
                        if let Err(error) = self.workspace.clear_thread_opening(&space.id) {
                            tracing::warn!(thread = %space.id, %error, "a space's opening wasn't settled");
                        }
                    }
                    Next::Watch => watch = true,
                    Next::Retry => retry = true,
                }
            }
            tokio::select! {
                changed = threads.changed() => if changed.is_err() { return },
                changed = rows.changed(), if watch => if changed.is_err() { return },
                () = tokio::time::sleep(RETRY), if watch || retry => {}
            }
        }
    }

    async fn open(&self, space: &Thread, begun: &mut HashSet<String>) -> Next {
        if self.sessions.turn_in_flight(&space.id)
            || self.sessions.reviving(&space.id)
            || self.sessions.revival_pending(&space.id)
        {
            return Next::Watch;
        }
        let Ok(handle) = self.doc_host.open(&space.id) else {
            return Next::Retry;
        };
        let (Ok(entries), Ok(commands)) = (handle.doc().read_entries_shared(), handle.doc().read_commands()) else {
            return Next::Retry;
        };
        let id = opening_id(&space.id);
        let written = entries.iter().any(|entry| entry.id != id);
        let sent = commands.iter().any(|command| {
            command.status == SessionCommandStatus::Pending
                && matches!(command.payload, SessionCommandPayload::Run { .. } | SessionCommandPayload::Steer { .. })
        });
        if written || sent || begun.contains(&space.id) {
            return Next::Settled;
        }
        begun.insert(space.id.clone());
        let project = space.space_id.as_deref().and_then(|project| {
            let projects = self.workspace.read_spaces().ok()?;
            let project = projects.into_iter().find(|p| p.id == project)?;
            Some(project.name.unwrap_or(project.path))
        });
        let text = delegation::opening_message(space.title.as_deref(), project.as_deref(), space.goal.as_deref());
        match self.doc_host.deliver_wake(&space.id, &id, &text).await {
            Ok(true) => Next::Watch,
            Ok(false) => {
                begun.remove(&space.id);
                Next::Retry
            }
            Err(error) => {
                tracing::warn!(thread = %space.id, %error, "a new space couldn't open");
                let written = handle
                    .write_user_message(&id, &text, chrono::Utc::now().timestamp_millis())
                    .map_err(|error| error.to_string())
                    .and_then(|()| handle.note_turn_failure(&id, &error.to_string()).map_err(|error| error.to_string()));
                if let Err(error) = written {
                    tracing::warn!(thread = %space.id, %error, "noting why a space couldn't open failed");
                }
                self.sessions.failed_to_start(&space.id);
                Next::Settled
            }
        }
    }
}
