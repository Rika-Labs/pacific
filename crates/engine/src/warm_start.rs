use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use tokio::sync::watch;
use pacific_proto::{HarnessId, RunRequest};

use super::{Inner, SessionsEngine, lock};
use crate::EngineError;

pub(crate) const OPEN_LEASE: Duration = Duration::from_secs(60);

fn lease(inner: &Inner, typed: bool) -> Duration {
    if let Some((open, on_typed)) = *lock(&inner.warm_leases) {
        return if typed { on_typed } else { open };
    }
    let ms = |key: &str| {
        std::env::var(key)
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(Duration::from_millis)
    };
    if typed {
        ms("PACIFIC_WARM_TYPED_MS").unwrap_or(super::AGENT_IDLE_STOP)
    } else {
        ms("PACIFIC_WARM_OPEN_MS").unwrap_or(OPEN_LEASE)
    }
}

const MAX_WARM: usize = 4;

const LAUNCH_WAIT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Launch {
    Launching,
    Ready,
    Failed,
}

pub(super) struct WarmStart {
    harness: HarnessId,
    asked: RunRequest,
    key: String,
    generation: u64,
    launch: watch::Receiver<Launch>,
    parked: Option<Parked>,
    renewed: Instant,
    lease: Duration,
}

pub(super) struct Parked {
    pub(super) tools_mode: super::PacificToolsMode,
    pub(super) mcp: Option<pacific_proto::McpServer>,
    pub(super) grant: Option<pacific_mcp::http::Grant>,
    pub(super) extra_mcp: Vec<pacific_proto::McpServer>,
    pub(super) extra_grants: Vec<pacific_mcp::http::Grant>,
    pub(super) system_instructions: Option<String>,
    pub(super) disable_native_subagents: bool,
    pub(super) execution_lease: Arc<tokio::sync::OwnedRwLockReadGuard<()>>,
    pub(super) credential: Option<String>,
    pub(super) binary: Option<String>,
    pub(super) side_threads_only: bool,
    pub(super) code_mode: bool,
    pub(super) pacific_mcp_only: bool,
    pub(super) delegation: pacific_mcp::Delegation,
    pub(super) extra_mcp_key: [u8; 32],
    pub(super) run_file: Option<std::path::PathBuf>,
    made_folder: Option<std::path::PathBuf>,
}

pub(super) struct Taken {
    pub(super) key: String,
    pub(super) parked: Parked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum WarmOutcome {
    Started,
    Renewed,
    Unsupported,
}

fn same_ask(a: &RunRequest, b: &RunRequest) -> bool {
    a.harness == b.harness
        && a.model == b.model
        && a.reasoning == b.reasoning
        && a.model_options == b.model_options
        && a.cwd == b.cwd
        && a.sandbox == b.sandbox
        && a.access == b.access
        && a.plan == b.plan
        && a.code_mode == b.code_mode
        && a.pacific_mcp_only == b.pacific_mcp_only
        && a.auto_approve == b.auto_approve
}

fn next_generation() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl SessionsEngine {
    pub async fn warm_start(
        &self,
        thread_id: &str,
        harness_id: HarnessId,
        mut request: RunRequest,
        typed: bool,
    ) -> Result<WarmOutcome, EngineError> {
        if thread_id.trim().is_empty() {
            return Err(EngineError::Other(
                "a warm start needs the thread's id".into(),
            ));
        }
        if std::env::var("PACIFIC_WARM_START").is_ok_and(|v| v == "0")
            || self
                .inner
                .shutting_down
                .load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(WarmOutcome::Unsupported);
        }
        if self.inner.thread_known(thread_id) || request.worktree.is_some() {
            self.warm_stop(thread_id).await;
            return Ok(WarmOutcome::Unsupported);
        }
        let harness = self.inner.registry.resolve(harness_id)?;
        if !harness.prewarms() || self.inner.registry.update_pending(harness_id) {
            self.warm_stop(thread_id).await;
            return Ok(WarmOutcome::Unsupported);
        }
        request.harness = Some(harness_id);
        request.code_mode = self.inner.registry.code_mode(harness_id);
        request.pacific_mcp_only = self.inner.pacific_mcp_only(harness_id);
        request.prompt.clear();
        request.attachments.clear();
        request.mcp = None;
        request.extra_mcp.clear();
        request.env.clear();
        request.resume = None;
        if pacific_proto::projectless::is_home_cwd(&request.cwd) {
            request.cwd = pacific_proto::projectless::scratch_cwd(thread_id, chrono::Utc::now());
        }
        {
            let mut warm = lock(&self.inner.warm);
            if let Some(w) = warm.get_mut(thread_id)
                && w.harness == harness_id
                && same_ask(&w.asked, &request)
                && *w.launch.borrow() != Launch::Failed
            {
                w.renewed = Instant::now();
                w.lease = w.lease.max(lease(&self.inner, typed));
                return Ok(WarmOutcome::Renewed);
            }
        }
        if let Some(old) = lock(&self.inner.warm).remove(thread_id) {
            let inner = self.inner.clone();
            let thread = thread_id.to_owned();
            tokio::spawn(async move { end_warm(&inner, &thread, old).await });
        }
        let generation = next_generation();
        let key = format!("{thread_id}#{generation}");
        let (launched, launch) = watch::channel(Launch::Launching);
        {
            let mut warm = lock(&self.inner.warm);
            if warm.len() >= MAX_WARM {
                return Ok(WarmOutcome::Unsupported);
            }
            warm.insert(
                thread_id.to_owned(),
                WarmStart {
                    harness: harness_id,
                    asked: request.clone(),
                    key: key.clone(),
                    generation,
                    launch,
                    parked: None,
                    renewed: Instant::now(),
                    lease: lease(&self.inner, typed),
                },
            );
        }
        if lock(&self.inner.runs).contains_key(thread_id) {
            take_generation(&self.inner, thread_id, generation);
            let _ = launched.send(Launch::Failed);
            return Ok(WarmOutcome::Unsupported);
        }
        self.watch_lease(thread_id.to_owned(), generation);
        let engine = self.clone();
        let thread = thread_id.to_owned();
        let launch = tokio::spawn(async move {
            let outcome = engine
                .launch_warm(&thread, harness_id, &key, generation, request)
                .await;
            let state = match &outcome {
                Ok(true) => Launch::Ready,
                Ok(false) => Launch::Failed,
                Err(message) => {
                    tracing::info!(thread = %thread, %message, "warm start failed");
                    if let Some(warm) = take_generation(&engine.inner, &thread, generation) {
                        end_warm(&engine.inner, &thread, warm).await;
                    }
                    Launch::Failed
                }
            };
            let _ = launched.send(state);
            state
        });
        match launch.await {
            Ok(Launch::Ready) => {
                tracing::info!(thread = %thread_id, harness = ?harness_id, "warm start");
                Ok(WarmOutcome::Started)
            }
            _ => Ok(WarmOutcome::Unsupported),
        }
    }

    async fn launch_warm(
        &self,
        thread_id: &str,
        harness_id: HarnessId,
        key: &str,
        generation: u64,
        mut request: RunRequest,
    ) -> Result<bool, String> {
        let harness = self
            .inner
            .registry
            .resolve(harness_id)
            .map_err(|e| e.to_string())?;
        let execution_lease = tokio::time::timeout(
            Duration::from_secs(2),
            self.inner.registry.execution_lease(harness_id),
        )
        .await
        .map_err(|_| "its CLI is being updated".to_owned())?;
        let scratch_root = self.scratch_root();
        let made_folder = pacific_proto::projectless::is_scratch_cwd(&request.cwd)
            .then(|| {
                let name = request.cwd.trim().rsplit('/').next().unwrap_or_default();
                scratch_root.join(name)
            })
            .filter(|folder| !folder.exists());
        let launched = async {
            request.cwd = crate::repos::resolve_thread_cwd(&request.cwd, &scratch_root)?;
            let side_threads_only = self.inner.side_threads_only(thread_id, harness_id);
            let delegation = self.inner.delegation(thread_id);
            self.inner.refresh_mcp_servers_for_run().await;
            let setup = self.inner.build_pacific_tools(
                thread_id,
                harness_id,
                &request,
                side_threads_only,
                harness.wakes_on_background(),
            );
            let tools_mode = setup.mode;
            let mcp = setup.mcp;
            let grant = setup.grant;
            let run_file = setup.run_file;
            let include_managed_external_mcp = setup.include_managed_external_mcp;
            let system_instructions = setup.system_instructions;
            let disable_native_subagents = setup.disable_native_subagents;
            request.mcp = mcp.clone();
            request.system_instructions = system_instructions.clone();
            request.disable_native_subagents = disable_native_subagents;
            let extra_origin = grant
                .as_ref()
                .map(|g| g.origin().clone())
                .unwrap_or_else(|| pacific_mcp::Origin {
                    thread_id: Some(thread_id.to_owned()),
                    device_id: Some(self.inner.device_id.clone()),
                    access: request.effective_access(),
                    cwd: Some(request.cwd.clone()),
                    ..Default::default()
                });
            let (extra_mcp, extra_grants) = self
                .inner
                .extra_mcp_servers(Some(&extra_origin), include_managed_external_mcp);
            request.extra_mcp = extra_mcp.clone();
            let extra_mcp_key = super::extra_mcp_digest(&request.extra_mcp);
            request.env.insert(
                pacific_proto::ORIGIN_ENV.into(),
                pacific_proto::thread_origin(thread_id),
            );
            if let Some(path) = run_file.as_ref() {
                request.env.insert(
                    pacific_proto::McpServer::RUN_FILE_ENV.into(),
                    path.to_string_lossy().into_owned(),
                );
            }
            self.inner
                .registry
                .prepare_run(harness_id, Some(thread_id), &mut request)
                .await
                .map_err(|message| format!("not prepared: {message}"))?;
            let credential = self
                .inner
                .registry
                .run_credential(harness_id, Some(thread_id))
                .await;
            let binary = {
                let harness = harness.clone();
                tokio::task::spawn_blocking(move || super::binary_identity(harness.as_ref()))
                    .await
                    .ok()
                    .flatten()
            };
            if !self.is_current(thread_id, generation) {
                return Ok(None);
            }
            let code_mode = request.code_mode;
            let pacific_mcp_only = request.pacific_mcp_only;
            harness
                .prewarm(key, request)
                .await
                .map_err(|e| e.to_string())?;
            Ok::<_, String>(Some(Parked {
                tools_mode,
                mcp,
                grant,
                extra_mcp,
                extra_grants,
                system_instructions,
                disable_native_subagents,
                execution_lease: Arc::new(execution_lease),
                credential,
                binary,
                side_threads_only,
                code_mode,
                pacific_mcp_only,
                delegation,
                extra_mcp_key,
                run_file,
                made_folder: made_folder.clone(),
            }))
        };
        let parked = match launched.await {
            Ok(Some(parked)) => parked,
            Ok(None) => {
                remove_if_empty(made_folder.as_deref());
                return Ok(false);
            }
            Err(message) => {
                remove_if_empty(made_folder.as_deref());
                return Err(message);
            }
        };
        let unclaimed = {
            let mut warm = lock(&self.inner.warm);
            match warm.get_mut(thread_id).filter(|w| w.generation == generation) {
                Some(w) => {
                    w.parked = Some(parked);
                    None
                }
                None => Some(parked),
            }
        };
        match unclaimed {
            None => Ok(true),
            Some(parked) => {
                harness.discard_warm(key).await;
                remove_if_empty(parked.made_folder.as_deref());
                Ok(false)
            }
        }
    }

    fn is_current(&self, thread_id: &str, generation: u64) -> bool {
        lock(&self.inner.warm)
            .get(thread_id)
            .is_some_and(|w| w.generation == generation)
    }

    pub async fn warm_stop(&self, thread_id: &str) {
        self.inner.stop_warm(thread_id).await;
    }

    pub async fn warm_stop_all(&self) {
        let all: Vec<(String, WarmStart)> = lock(&self.inner.warm).drain().collect();
        futures::future::join_all(
            all.into_iter()
                .map(|(thread_id, warm)| async move { end_warm(&self.inner, &thread_id, warm).await }),
        )
        .await;
    }

    pub fn set_warm_leases(&self, open: Duration, typed: Duration) {
        *lock(&self.inner.warm_leases) = Some((open, typed));
    }

    pub fn warm_threads(&self) -> Vec<String> {
        lock(&self.inner.warm).keys().cloned().collect()
    }

    fn scratch_root(&self) -> std::path::PathBuf {
        self.inner
            .scratch_root
            .get()
            .cloned()
            .unwrap_or_else(|| crate::repos::home_dir().join(pacific_proto::HOME_FOLDER).join("scratch"))
    }

    fn watch_lease(&self, thread_id: String, generation: u64) {
        let inner = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            let mut wait = Duration::ZERO;
            loop {
                tokio::time::sleep(wait).await;
                let Some(inner) = inner.upgrade() else { return };
                let (renewed, lease) = match lock(&inner.warm).get(&thread_id) {
                    Some(warm) if warm.generation == generation => (warm.renewed, warm.lease),
                    _ => return,
                };
                let left = lease.saturating_sub(renewed.elapsed());
                if !left.is_zero() {
                    wait = left;
                    continue;
                }
                if let Some(warm) = take_generation(&inner, &thread_id, generation) {
                    tracing::info!(thread = %thread_id, "warm start stopped: its lease ran out");
                    end_warm(&inner, &thread_id, warm).await;
                }
                return;
            }
        });
    }
}

impl Inner {
    fn thread_known(&self, thread_id: &str) -> bool {
        lock(&self.runs).contains_key(thread_id)
            || self
                .workspace()
                .is_some_and(|ws| ws.thread_deleted(thread_id) || !matches!(ws.thread(thread_id), Ok(None)))
    }

    pub(super) async fn take_warm(&self, thread_id: &str, harness_id: HarnessId) -> Option<Taken> {
        let (generation, mut launch) = {
            let warm = lock(&self.warm);
            let w = warm.get(thread_id)?;
            (w.generation, w.launch.clone())
        };
        let _ = tokio::time::timeout(
            LAUNCH_WAIT,
            launch.wait_for(|launch| *launch != Launch::Launching),
        )
        .await;
        let mut warm = take_generation(self, thread_id, generation)?;
        if warm.harness != harness_id || warm.parked.is_none() {
            tracing::info!(thread = %thread_id, "warm start not used: not parked, or another agent");
            end_warm(self, thread_id, warm).await;
            return None;
        }
        let mut parked = warm.parked.take()?;
        parked.made_folder = None;
        Some(Taken {
            key: std::mem::take(&mut warm.key),
            parked,
        })
    }

    pub(super) async fn stop_warm(&self, thread_id: &str) {
        let Some(warm) = lock(&self.warm).remove(thread_id) else {
            return;
        };
        end_warm(self, thread_id, warm).await;
    }

    pub(super) async fn discard_taken(
        &self,
        harness: &dyn pacific_harness::Harness,
        thread_id: &str,
        taken: Taken,
        why: &str,
    ) {
        tracing::info!(thread = %thread_id, why, "warm start not used");
        harness.discard_warm(&taken.key).await;
        drop(taken);
    }
}

fn take_generation(inner: &Inner, thread_id: &str, generation: u64) -> Option<WarmStart> {
    let mut warm = lock(&inner.warm);
    if warm
        .get(thread_id)
        .is_some_and(|w| w.generation == generation)
    {
        warm.remove(thread_id)
    } else {
        None
    }
}

async fn end_warm(inner: &Inner, thread_id: &str, warm: WarmStart) {
    if let Some(parked) = &warm.parked {
        if let Ok(harness) = inner.registry.resolve(warm.harness) {
            harness.discard_warm(&warm.key).await;
        }
        remove_if_empty(parked.made_folder.as_deref());
    }
    tracing::info!(thread = %thread_id, "warm start stopped");
    drop(warm);
}

fn remove_if_empty(folder: Option<&std::path::Path>) {
    if let Some(folder) = folder {
        let _ = std::fs::remove_dir(folder);
    }
}
