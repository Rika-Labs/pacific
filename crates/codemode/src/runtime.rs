use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rquickjs::function::Async as JsAsync;
use rquickjs::{
    AsyncContext, AsyncRuntime, CatchResultExt, CaughtError, Ctx, Function, Persistent, Promise,
    Value,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use tokio::sync::{Notify, Semaphore};
use uuid::Uuid;

use crate::sdk::{bootstrap_js, is_supported_op};
use crate::workflow::{MAX_WORKFLOW_STEPS, WorkflowCache, canonical_sha256, validate_run_id};
use crate::{CodeModeError, CodeModeHost};

/// Default sandbox memory ceiling (32 MiB).
pub const DEFAULT_MEMORY_LIMIT_BYTES: usize = 32 * 1024 * 1024;
/// Hard upper bound on sandbox memory ceiling (64 MiB).
pub const MAX_MEMORY_LIMIT_BYTES: usize = 64 * 1024 * 1024;
/// Default sandbox JS stack ceiling (512 KiB).
pub const DEFAULT_MAX_STACK_BYTES: usize = 512 * 1024;
/// Hard upper bound on sandbox JS stack ceiling (1 MiB).
pub const MAX_STACK_BYTES: usize = 1024 * 1024;
/// Default wall-clock execution timeout (30 seconds).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
/// Hard upper bound on execution timeout (600 seconds).
pub const MAX_TIMEOUT: Duration = Duration::from_secs(600);
/// Default maximum number of host calls per execution.
pub const DEFAULT_MAX_HOST_CALLS: usize = 128;
/// Hard upper bound on host calls per execution.
pub const MAX_HOST_CALLS: usize = 256;
/// Default maximum serialized JSON output size (32 KiB).
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 32 * 1024;
/// Hard upper bound on serialized JSON output size (128 KiB).
pub const MAX_OUTPUT_BYTES: usize = 128 * 1024;
/// Default maximum total captured console log bytes (8 KiB).
pub const DEFAULT_MAX_LOG_BYTES: usize = 8 * 1024;
/// Hard upper bound on total captured console log bytes (32 KiB).
pub const MAX_LOG_BYTES: usize = 32 * 1024;
/// Maximum number of concurrent Code Mode executions allowed per runtime instance.
pub const MAX_CONCURRENT_RUNS: usize = 8;

/// Dedicated OS thread stack size so Rust + QuickJS frames never exhaust OS stack
/// before QuickJS's configured `max_stack_bytes` guard fires.
const WORKER_THREAD_STACK_BYTES: usize = 8 * 1024 * 1024;

/// Strict sandbox resource limits enforced on every Code Mode execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecLimits {
    pub memory_limit_bytes: usize,
    pub max_stack_bytes: usize,
    pub timeout: Duration,
    pub max_host_calls: usize,
    pub max_output_bytes: usize,
    pub max_log_bytes: usize,
}

impl Default for ExecLimits {
    fn default() -> Self {
        Self {
            memory_limit_bytes: DEFAULT_MEMORY_LIMIT_BYTES,
            max_stack_bytes: DEFAULT_MAX_STACK_BYTES,
            timeout: DEFAULT_TIMEOUT,
            max_host_calls: DEFAULT_MAX_HOST_CALLS,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            max_log_bytes: DEFAULT_MAX_LOG_BYTES,
        }
    }
}

impl ExecLimits {
    /// Returns `timeout` clamped to `[1ms, MAX_TIMEOUT]`.
    pub fn effective_timeout(&self) -> Duration {
        self.timeout
            .clamp(Duration::from_millis(1), MAX_TIMEOUT)
    }

    /// Enforces hard server-side maximums on every sandbox limit.
    pub fn clamped(self) -> Self {
        Self {
            memory_limit_bytes: self.memory_limit_bytes.clamp(1024, MAX_MEMORY_LIMIT_BYTES),
            max_stack_bytes: self.max_stack_bytes.clamp(1024, MAX_STACK_BYTES),
            timeout: self.effective_timeout(),
            max_host_calls: self.max_host_calls.min(MAX_HOST_CALLS),
            max_output_bytes: self.max_output_bytes.min(MAX_OUTPUT_BYTES),
            max_log_bytes: self.max_log_bytes.min(MAX_LOG_BYTES),
        }
    }
}

/// Request to execute a sandboxed JavaScript Code Mode script.
#[derive(Debug, Clone)]
pub struct ExecRequest {
    pub code: String,
    pub run_id: Option<String>,
    pub resume_from_run_id: Option<String>,
    pub limits: ExecLimits,
}

impl ExecRequest {
    /// Convenience constructor with default sandbox limits.
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            run_id: None,
            resume_from_run_id: None,
            limits: ExecLimits::default(),
        }
    }
}

/// Execution telemetry returned alongside every successful Code Mode result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExecMetrics {
    pub duration_ms: u64,
    pub host_calls: usize,
    pub cached_workflow_steps: usize,
    pub raw_host_response_bytes: usize,
    pub returned_bytes: usize,
    pub compression_ratio: f64,
}

/// Result of a completed Code Mode execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExecResult {
    pub value: JsonValue,
    pub truncated: bool,
    pub logs: Vec<String>,
    pub run_id: String,
    pub metrics: ExecMetrics,
}

/// Sandboxed QuickJS Code Mode runtime executor.
#[derive(Clone)]
pub struct CodeModeRuntime {
    cache: WorkflowCache,
    semaphore: Arc<Semaphore>,
}

impl Default for CodeModeRuntime {
    fn default() -> Self {
        Self::new(WorkflowCache::in_memory())
    }
}

impl CodeModeRuntime {
    /// Creates a runtime backed by the supplied `WorkflowCache`.
    pub fn new(cache: WorkflowCache) -> Self {
        Self {
            cache,
            semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_RUNS)),
        }
    }

    /// Creates a runtime backed by an ephemeral in-memory workflow cache.
    pub fn in_memory() -> Self {
        Self::new(WorkflowCache::in_memory())
    }

    /// Returns a handle to the underlying workflow cache.
    pub fn cache(&self) -> &WorkflowCache {
        &self.cache
    }

    /// Executes `request` inside a freshly initialized, isolated QuickJS sandbox.
    pub async fn execute(
        &self,
        host: Arc<dyn CodeModeHost>,
        mut request: ExecRequest,
    ) -> Result<ExecResult, CodeModeError> {
        let run_id = match request.run_id.clone() {
            Some(id) => {
                validate_run_id(&id)?;
                id
            }
            None => format!("run-{}", Uuid::new_v4()),
        };
        if let Some(ref resume_id) = request.resume_from_run_id {
            validate_run_id(resume_id)?;
        }

        request.limits = request.limits.clamped();
        let timeout = request.limits.effective_timeout();

        let permit = self
            .semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| CodeModeError::Runtime("codemode concurrency semaphore closed".into()))?;

        let host: Arc<dyn CodeModeHost> =
            Arc::new(OnCallersRuntime { host, runtime: tokio::runtime::Handle::current() });
        let cache = self.cache.clone();
        let state = Arc::new(SharedState::new());
        let mut cancel_guard = CancelOnDrop {
            state: state.clone(),
            completed: false,
        };
        let worker_state = state.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();

        let spawn_res = std::thread::Builder::new()
            .name("pacific-codemode".into())
            .stack_size(WORKER_THREAD_STACK_BYTES)
            .spawn(move || {
                // Keep the concurrency slot occupied until the worker thread actually exits.
                let _permit = permit;
                let outcome =
                    run_in_worker_thread(host, cache, request, run_id, timeout, worker_state);
                let _ = tx.send(outcome);
            });

        if let Err(e) = spawn_res {
            cancel_guard.completed = true;
            return Err(CodeModeError::Runtime(format!(
                "failed to spawn codemode worker thread: {e}"
            )));
        }

        let res = rx.await;
        cancel_guard.completed = true;
        res.map_err(|_| CodeModeError::Runtime("codemode worker thread exited unexpectedly".into()))?
    }
}

/// Runs host calls on the caller's runtime: the worker thread's own has no I/O, so a host that starts a process or opens
/// a socket would panic there.
struct OnCallersRuntime {
    host: Arc<dyn CodeModeHost>,
    runtime: tokio::runtime::Handle,
}

#[async_trait::async_trait]
impl CodeModeHost for OnCallersRuntime {
    async fn invoke(&self, op: &str, args: JsonValue) -> Result<JsonValue, String> {
        let (host, op) = (self.host.clone(), op.to_owned());
        // Dropped with the script, which stops the call too.
        let mut call = tokio::task::JoinSet::new();
        call.spawn_on(async move { host.invoke(&op, args).await }, &self.runtime);
        match call.join_next().await {
            Some(Ok(reply)) => reply,
            _ => Err("the call failed inside Pacific".into()),
        }
    }
}

struct CancelOnDrop {
    state: Arc<SharedState>,
    completed: bool,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if !self.completed {
            self.state.timed_out.store(true, Ordering::SeqCst);
            self.state.cancel_notify.notify_waiters();
        }
    }
}

#[derive(Default)]
struct LogBuffer {
    lines: Vec<String>,
    bytes: usize,
    truncated: bool,
}

impl LogBuffer {
    fn push(&mut self, level: &str, text: &str, max_bytes: usize) {
        if self.truncated || max_bytes == 0 {
            return;
        }
        let line = match level {
            "warn" => format!("[warn] {text}"),
            "error" => format!("[error] {text}"),
            _ => text.to_owned(),
        };
        let remaining = max_bytes.saturating_sub(self.bytes);
        if remaining == 0 {
            self.truncated = true;
            return;
        }
        if line.len() <= remaining {
            self.bytes += line.len();
            self.lines.push(line);
        } else {
            let marker = "...[logs truncated]";
            let prefix_len = remaining.saturating_sub(marker.len());
            let mut clipped = truncate_utf8(&line, prefix_len).to_owned();
            if marker.len() <= remaining {
                clipped.push_str(marker);
            } else {
                clipped = truncate_utf8(&line, remaining).to_owned();
            }
            self.bytes += clipped.len();
            self.lines.push(clipped);
            self.truncated = true;
        }
    }
}

struct SharedState {
    host_calls: AtomicUsize,
    workflow_ops: AtomicUsize,
    raw_host_response_bytes: AtomicUsize,
    cached_workflow_steps: AtomicUsize,
    timed_out: AtomicBool,
    max_host_calls_hit: AtomicBool,
    cancel_notify: Notify,
    last_host_errors: Mutex<HashMap<String, (String, String)>>,
    logs: Mutex<LogBuffer>,
}

impl SharedState {
    fn new() -> Self {
        Self {
            host_calls: AtomicUsize::new(0),
            workflow_ops: AtomicUsize::new(0),
            raw_host_response_bytes: AtomicUsize::new(0),
            cached_workflow_steps: AtomicUsize::new(0),
            timed_out: AtomicBool::new(false),
            max_host_calls_hit: AtomicBool::new(false),
            cancel_notify: Notify::new(),
            last_host_errors: Mutex::new(HashMap::new()),
            logs: Mutex::new(LogBuffer::default()),
        }
    }
}

fn run_in_worker_thread(
    host: Arc<dyn CodeModeHost>,
    cache: WorkflowCache,
    request: ExecRequest,
    run_id: String,
    timeout: Duration,
    state: Arc<SharedState>,
) -> Result<ExecResult, CodeModeError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|e| CodeModeError::Runtime(format!("failed to create tokio runtime: {e}")))?;

    let local = tokio::task::LocalSet::new();
    local.block_on(
        &rt,
        execute_on_local_thread(host, cache, request, run_id, timeout, state),
    )
}

async fn execute_on_local_thread(
    host: Arc<dyn CodeModeHost>,
    cache: WorkflowCache,
    request: ExecRequest,
    run_id: String,
    timeout: Duration,
    state: Arc<SharedState>,
) -> Result<ExecResult, CodeModeError> {
    let started = Instant::now();
    let deadline = started + timeout;
    let limits = request.limits;

    let cancel_fut = state.cancel_notify.notified();
    tokio::pin!(cancel_fut);
    cancel_fut.as_mut().enable();
    if state.timed_out.load(Ordering::SeqCst) {
        return Err(CodeModeError::Timeout {
            timeout_ms: timeout.as_millis() as u64,
        });
    }

    let qjs_rt = AsyncRuntime::new()
        .map_err(|e| CodeModeError::Runtime(format!("failed to initialize QuickJS runtime: {e}")))?;
    qjs_rt.set_memory_limit(limits.memory_limit_bytes).await;
    qjs_rt.set_max_stack_size(limits.max_stack_bytes).await;

    let interrupt_state = state.clone();
    qjs_rt
        .set_interrupt_handler(Some(Box::new(move || {
            if interrupt_state.timed_out.load(Ordering::SeqCst) || Instant::now() >= deadline {
                interrupt_state.timed_out.store(true, Ordering::SeqCst);
                return true;
            }
            false
        })))
        .await;

    let qjs_ctx = AsyncContext::full(&qjs_rt)
        .await
        .map_err(|e| CodeModeError::Runtime(format!("failed to create QuickJS context: {e}")))?;

    let wrapped_script = normalize_script(&request.code);
    let resume_from = request.resume_from_run_id;
    let current_run_id = run_id.clone();
    let saved_host_err_lookup: Rc<RefCell<Option<Persistent<Function<'static>>>>> =
        Rc::new(RefCell::new(None));
    let lookup_slot = Rc::clone(&saved_host_err_lookup);

    let exec_future = qjs_ctx.async_with(async |ctx| -> Result<String, CodeModeError> {
        install_host_bindings(
            &ctx,
            host,
            cache,
            current_run_id,
            resume_from,
            limits.clone(),
            state.clone(),
        )
        .map_err(|e| classify_js_error(e, &limits, &state, timeout))?;

        let host_err_lookup: Function<'_> = ctx
            .eval(bootstrap_js())
            .catch(&ctx)
            .map_err(|e| classify_caught_error(e, None, &limits, &state, timeout))?;
        *lookup_slot.borrow_mut() = Some(Persistent::save(&ctx, host_err_lookup.clone()));

        let promise: Promise<'_> = ctx
            .eval(wrapped_script)
            .catch(&ctx)
            .map_err(|e| classify_caught_error(e, Some(&host_err_lookup), &limits, &state, timeout))?;

        let result_json = promise
            .into_future::<String>()
            .await
            .catch(&ctx)
            .map_err(|e| classify_caught_error(e, Some(&host_err_lookup), &limits, &state, timeout))?;

        Ok(result_json)
    });

    let raw_outcome = tokio::select! {
        res = tokio::time::timeout(timeout, exec_future) => match res {
            Ok(Ok(res)) => res,
            Ok(Err(job_err)) => {
                if state.timed_out.load(Ordering::SeqCst) {
                    return Err(CodeModeError::Timeout {
                        timeout_ms: timeout.as_millis() as u64,
                    });
                }
                if state.max_host_calls_hit.load(Ordering::Relaxed) {
                    return Err(CodeModeError::MaxHostCallsExceeded {
                        limit: limits.max_host_calls,
                    });
                }
                let saved = saved_host_err_lookup.borrow_mut().take();
                let resolved = qjs_ctx
                    .with(|ctx| {
                        let val = match job_err.into_value(&ctx) {
                            Ok(v) => v,
                            Err(e) => return (None, e.to_string()),
                        };
                        let host_err = saved
                            .and_then(|p| p.restore(&ctx).ok())
                            .and_then(|f| lookup_host_error_from_value(&f, &val, &state));
                        let detail = format_js_value(&ctx, val);
                        (host_err, detail)
                    })
                    .await;
                if let (Some((op, message)), _) = resolved {
                    return Err(CodeModeError::HostError { op, message });
                }
                return Err(classify_error_message(&resolved.1, &limits, &state, timeout));
            }
            Err(_elapsed) => {
                state.timed_out.store(true, Ordering::SeqCst);
                state.cancel_notify.notify_waiters();
                return Err(CodeModeError::Timeout {
                    timeout_ms: timeout.as_millis() as u64,
                });
            }
        },
        _ = &mut cancel_fut => {
            state.timed_out.store(true, Ordering::SeqCst);
            return Err(CodeModeError::Timeout {
                timeout_ms: timeout.as_millis() as u64,
            });
        }
    };

    let cancel_fut = state.cancel_notify.notified();
    tokio::pin!(cancel_fut);
    cancel_fut.as_mut().enable();
    if state.timed_out.load(Ordering::SeqCst) {
        return Err(CodeModeError::Timeout {
            timeout_ms: timeout.as_millis() as u64,
        });
    }
    if state.max_host_calls_hit.load(Ordering::Relaxed) {
        return Err(CodeModeError::MaxHostCallsExceeded {
            limit: limits.max_host_calls,
        });
    }

    let raw_json_str = raw_outcome?;
    let parsed_value: JsonValue = serde_json::from_str(&raw_json_str).map_err(|e| {
        CodeModeError::ScriptError {
            message: format!("failed to parse script JSON return value: {e}"),
        }
    })?;

    let (value, truncated, returned_bytes) =
        enforce_output_limit(parsed_value, limits.max_output_bytes);

    let host_calls = state.host_calls.load(Ordering::Relaxed);
    let raw_host_response_bytes = state.raw_host_response_bytes.load(Ordering::Relaxed);
    let cached_workflow_steps = state.cached_workflow_steps.load(Ordering::Relaxed);
    let compression_ratio = if raw_host_response_bytes > 0 {
        raw_host_response_bytes as f64 / returned_bytes.max(1) as f64
    } else {
        1.0
    };

    let logs = state
        .logs
        .lock()
        .map(|buf| buf.lines.clone())
        .unwrap_or_default();

    Ok(ExecResult {
        value,
        truncated,
        logs,
        run_id,
        metrics: ExecMetrics {
            duration_ms: started.elapsed().as_millis() as u64,
            host_calls,
            cached_workflow_steps,
            raw_host_response_bytes,
            returned_bytes,
            compression_ratio,
        },
    })
}

fn install_host_bindings<'js>(
    ctx: &Ctx<'js>,
    host: Arc<dyn CodeModeHost>,
    cache: WorkflowCache,
    run_id: String,
    resume_from_run_id: Option<String>,
    limits: ExecLimits,
    state: Arc<SharedState>,
) -> rquickjs::Result<()> {
    let globals = ctx.globals();

    // __pacific_invoke(op, argsJson) -> Promise<string>
    let invoke_state = state.clone();
    let max_host_calls = limits.max_host_calls;
    let invoke_fn = Function::new(
        ctx.clone(),
        JsAsync(move |op: String, args_json: String| {
            let host = host.clone();
            let state = invoke_state.clone();
            async move {
                if !is_supported_op(&op) {
                    return Ok::<String, rquickjs::Error>(
                        json!({
                            "ok": false,
                            "error": format!("Unsupported codemode op: {op}")
                        })
                        .to_string(),
                    );
                }

                let call_index = state.host_calls.fetch_add(1, Ordering::SeqCst);
                if call_index >= max_host_calls {
                    state.max_host_calls_hit.store(true, Ordering::Relaxed);
                    // Undo the speculative increment so reported host_calls matches executed calls.
                    state.host_calls.fetch_sub(1, Ordering::SeqCst);
                    return Ok(json!({
                        "ok": false,
                        "error": format!("Max host calls limit exceeded ({max_host_calls})")
                    })
                    .to_string());
                }

                let args: JsonValue = match serde_json::from_str(&args_json) {
                    Ok(v) => v,
                    Err(e) => {
                        return Ok(json!({
                            "ok": false,
                            "error": format!("Invalid JSON arguments for {op}: {e}")
                        })
                        .to_string());
                    }
                };

                match host.invoke(&op, args).await {
                    Ok(val) => {
                        let value_json =
                            serde_json::to_string(&val).unwrap_or_else(|_| "null".into());
                        state
                            .raw_host_response_bytes
                            .fetch_add(value_json.len(), Ordering::Relaxed);
                        Ok(json!({
                            "ok": true,
                            "valueJson": value_json
                        })
                        .to_string())
                    }
                    Err(err_msg) => {
                        let token = Uuid::new_v4().to_string();
                        if let Ok(mut map) = state.last_host_errors.lock() {
                            map.insert(token.clone(), (op.clone(), err_msg.clone()));
                        }
                        Ok(json!({
                            "ok": false,
                            "hostError": true,
                            "hostErrorToken": token,
                            "error": err_msg,
                        })
                        .to_string())
                    }
                }
            }
        }),
    )?;
    globals.set("__pacific_invoke", invoke_fn)?;

    // __pacific_log(level, text)
    let log_state = state.clone();
    let max_log_bytes = limits.max_log_bytes;
    let log_fn = Function::new(ctx.clone(), move |level: String, text: String| {
        if let Ok(mut buf) = log_state.logs.lock() {
            buf.push(&level, &text, max_log_bytes);
        }
    })?;
    globals.set("__pacific_log", log_fn)?;

    // __pacific_wf_lookup(key, inputJson) -> string
    let lookup_cache = cache.clone();
    let lookup_run_id = run_id.clone();
    let lookup_resume = resume_from_run_id;
    let lookup_state = state.clone();
    let wf_lookup_fn = Function::new(ctx.clone(), move |key: String, input_json: String| -> String {
        let input_val: JsonValue = match serde_json::from_str(&input_json) {
            Ok(v) => v,
            Err(e) => {
                return json!({
                    "hit": false,
                    "error": format!("Invalid workflow step input JSON for '{key}': {e}")
                })
                .to_string();
            }
        };
        let input_sha256 = canonical_sha256(&input_val);

        if let Some(ref resume_id) = lookup_resume {
            match lookup_cache.lookup(resume_id, &key, &input_sha256) {
                Ok(Some(cached_val)) => {
                    let op_idx = lookup_state.workflow_ops.fetch_add(1, Ordering::SeqCst);
                    if op_idx >= MAX_WORKFLOW_STEPS {
                        return json!({
                            "hit": false,
                            "error": format!("Workflow step persistence limit exceeded ({MAX_WORKFLOW_STEPS})")
                        })
                        .to_string();
                    }
                    if let Err(e) =
                        lookup_cache.record(&lookup_run_id, &key, &input_sha256, cached_val.clone())
                    {
                        return json!({
                            "hit": false,
                            "error": format!("Failed to persist resumed workflow step '{key}': {e}")
                        })
                        .to_string();
                    }
                    lookup_state
                        .cached_workflow_steps
                        .fetch_add(1, Ordering::Relaxed);
                    let value_json =
                        serde_json::to_string(&cached_val).unwrap_or_else(|_| "null".into());
                    return json!({
                        "hit": true,
                        "inputSha256": input_sha256,
                        "valueJson": value_json
                    })
                    .to_string();
                }
                Ok(None) => {}
                Err(e) => {
                    return json!({
                        "hit": false,
                        "error": format!("Workflow cache lookup failed for '{key}': {e}")
                    })
                    .to_string();
                }
            }
        }

        json!({
            "hit": false,
            "inputSha256": input_sha256
        })
        .to_string()
    })?;
    globals.set("__pacific_wf_lookup", wf_lookup_fn)?;

    // __pacific_wf_store(key, inputSha256, valueJson) -> string
    let store_state = state;
    let wf_store_fn = Function::new(
        ctx.clone(),
        move |key: String, input_sha256: String, value_json: String| -> String {
            let op_idx = store_state.workflow_ops.fetch_add(1, Ordering::SeqCst);
            if op_idx >= MAX_WORKFLOW_STEPS {
                return json!({
                    "ok": false,
                    "error": format!("Workflow step persistence limit exceeded ({MAX_WORKFLOW_STEPS})")
                })
                .to_string();
            }
            let value: JsonValue = match serde_json::from_str(&value_json) {
                Ok(v) => v,
                Err(e) => {
                    return json!({
                        "ok": false,
                        "error": format!("Invalid workflow step result JSON for '{key}': {e}")
                    })
                    .to_string();
                }
            };
            match cache.record(&run_id, &key, &input_sha256, value) {
                Ok(()) => json!({ "ok": true }).to_string(),
                Err(e) => json!({
                    "ok": false,
                    "error": format!("Failed to persist workflow step '{key}': {e}")
                })
                .to_string(),
            }
        },
    )?;
    globals.set("__pacific_wf_store", wf_store_fn)?;

    Ok(())
}

/// Normalizes user script input so arrow functions (`async () => ...`, `() => expr`),
/// function expressions, IIFEs, and plain async bodies all execute seamlessly.
pub fn normalize_script(code: &str) -> String {
    let trimmed = code.trim();
    if is_standalone_function_or_iife(trimmed) {
        let without_trailing = strip_trailing_comments_and_ws(trimmed);
        let expr = without_trailing
            .strip_suffix(';')
            .map(strip_trailing_comments_and_ws)
            .unwrap_or(without_trailing)
            .trim();
        format!(
            "(async () => {{\n  const __entry = (\n{expr}\n  );\n  const __res = typeof __entry === \"function\" ? await __entry() : await __entry;\n  return JSON.stringify(__res === undefined ? null : __res);\n}})()"
        )
    } else {
        format!(
            "(async () => {{\n  const __res = await (async () => {{\n{trimmed}\n  }})();\n  return JSON.stringify(__res === undefined ? null : __res);\n}})()"
        )
    }
}

fn is_standalone_function_or_iife(code: &str) -> bool {
    let s = skip_leading_comments_and_ws(code);
    let s = strip_trailing_comments_and_ws(s);
    if s.is_empty() {
        return false;
    }

    // Fast checks for unambiguous standalone forms:
    if let Some(rest) = s.strip_prefix("async") {
        let rest_ws = skip_leading_comments_and_ws(rest);
        let separated = rest_ws.len() < rest.len();
        if separated && rest_ws.starts_with("function") {
            return has_single_top_level_function(rest_ws);
        }
        if (separated || rest.starts_with('(')) && is_arrow_expr(rest_ws) {
            return true;
        }
    }

    if let Some(after) = s.strip_prefix("function")
        && (after.starts_with('(')
            || after.starts_with('*')
            || after.starts_with(char::is_whitespace))
    {
        return has_single_top_level_function(s);
    }

    if is_arrow_expr(s) {
        return true;
    }

    // Parenthesized expression / IIFE like `(async () => { ... })()`
    if s.starts_with('(')
        && let Some(close) = find_matching_delim(s, 0, b'(', b')')
    {
        let after = skip_leading_comments_and_ws(&s[close + 1..]);
        if after.starts_with('(')
            && let Some(call_close) = find_matching_delim(after, 0, b'(', b')')
        {
            let tail = skip_leading_comments_and_ws(&after[call_close + 1..]);
            return tail.is_empty() || tail == ";";
        }
        // `(async () => ...)` or `(() => ...)`
        let tail = after.strip_suffix(';').unwrap_or(after).trim();
        if tail.is_empty() {
            let inner = s[1..close].trim();
            return is_standalone_function_or_iife(inner);
        }
    }

    false
}

fn strip_trailing_comments_and_ws(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut last_code_end = 0usize;
    let mut prev_can_end_expr = false;

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b' ' | b'\t' | b'\r' | b'\n' => {
                i += 1;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i = skip_line_comment(bytes, i);
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let Some(next) = skip_block_comment(bytes, i) else {
                    return s.trim_end();
                };
                i = next;
            }
            b'\'' | b'"' => {
                let Some(next) = skip_quoted_string(bytes, i) else {
                    return s.trim_end();
                };
                i = next;
                last_code_end = i;
                prev_can_end_expr = true;
            }
            b'`' => {
                let Some(next) = skip_template_literal(bytes, i) else {
                    return s.trim_end();
                };
                i = next;
                last_code_end = i;
                prev_can_end_expr = true;
            }
            b'/' if !prev_can_end_expr => {
                if let Some(next) = skip_regex_literal(bytes, i) {
                    i = next;
                    last_code_end = i;
                    prev_can_end_expr = true;
                } else {
                    i += 1;
                    last_code_end = i;
                    prev_can_end_expr = false;
                }
            }
            b'+' | b'-' if bytes.get(i + 1) == Some(&b) && prev_can_end_expr => {
                i += 2;
                last_code_end = i;
                prev_can_end_expr = true;
            }
            _ => {
                if is_ident_start(b) {
                    let start = i;
                    i += 1;
                    while i < bytes.len() && is_ident_continue(bytes[i]) {
                        i += 1;
                    }
                    let word = &s[start..i];
                    last_code_end = i;
                    prev_can_end_expr = !matches!(
                        word,
                        "return"
                            | "throw"
                            | "typeof"
                            | "void"
                            | "delete"
                            | "await"
                            | "yield"
                            | "new"
                            | "in"
                            | "instanceof"
                            | "of"
                            | "case"
                            | "else"
                    );
                } else {
                    let ch_len = s[i..].chars().next().map_or(1, char::len_utf8);
                    i += ch_len;
                    last_code_end = i;
                    prev_can_end_expr = b.is_ascii_digit() || matches!(b, b')' | b']' | b'}');
                }
            }
        }
    }

    &s[..last_code_end]
}

fn is_arrow_expr(s: &str) -> bool {
    let after_arrow = if s.starts_with('(') {
        let Some(close) = find_matching_delim(s, 0, b'(', b')') else {
            return false;
        };
        let after = skip_leading_comments_and_ws(&s[close + 1..]);
        let Some(rest) = after.strip_prefix("=>") else {
            return false;
        };
        rest
    } else {
        // Single-identifier arrow: `x => ...`
        let ident_len = s
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'$')
            .count();
        if ident_len == 0 {
            return false;
        }
        let ident = &s[..ident_len];
        if matches!(
            ident,
            "return"
                | "const"
                | "let"
                | "var"
                | "if"
                | "for"
                | "while"
                | "throw"
                | "async"
                | "await"
                | "function"
                | "class"
                | "switch"
                | "try"
                | "do"
        ) {
            return false;
        }
        let after = skip_leading_comments_and_ws(&s[ident_len..]);
        let Some(rest) = after.strip_prefix("=>") else {
            return false;
        };
        rest
    };

    arrow_body_reaches_eof(after_arrow)
}

/// Returns `true` only if the arrow body (block or concise expression) extends all the way
/// to EOF (ignoring trailing comments and an optional single semicolon).
/// Fails safe by returning `false` on ambiguous/unclosed syntax so the script wraps as a body.
fn arrow_body_reaches_eof(after_arrow: &str) -> bool {
    let body = skip_leading_comments_and_ws(after_arrow);
    if body.is_empty() {
        return false;
    }

    if body.starts_with('{') {
        let Some(close) = find_matching_delim(body, 0, b'{', b'}') else {
            return false;
        };
        let tail = skip_leading_comments_and_ws(&body[close + 1..]);
        return tail.is_empty() || tail == ";";
    }

    let bytes = body.as_bytes();
    let mut i = 0usize;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut prev_can_end_expr = false;
    let mut saw_newline_since_expr_end = false;

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b' ' | b'\t' | b'\r' => {
                i += 1;
                continue;
            }
            b'\n' => {
                if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 && prev_can_end_expr {
                    saw_newline_since_expr_end = true;
                }
                i += 1;
                continue;
            }
            b'\'' | b'"' => {
                if saw_newline_since_expr_end {
                    return false;
                }
                let Some(next) = skip_quoted_string(bytes, i) else {
                    return false;
                };
                i = next;
                prev_can_end_expr = true;
                continue;
            }
            b'`' => {
                if saw_newline_since_expr_end {
                    return false;
                }
                let Some(next) = skip_template_literal(bytes, i) else {
                    return false;
                };
                i = next;
                prev_can_end_expr = true;
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i = skip_line_comment(bytes, i);
                if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 && prev_can_end_expr {
                    saw_newline_since_expr_end = true;
                }
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let Some(next) = skip_block_comment(bytes, i) else {
                    return false;
                };
                i = next;
                continue;
            }
            b'/' if !prev_can_end_expr => {
                let Some(next) = skip_regex_literal(bytes, i) else {
                    return false;
                };
                i = next;
                prev_can_end_expr = true;
                continue;
            }
            b'(' => {
                if saw_newline_since_expr_end {
                    return false;
                }
                paren_depth += 1;
                prev_can_end_expr = false;
                i += 1;
            }
            b')' => {
                if paren_depth == 0 {
                    return false;
                }
                paren_depth -= 1;
                prev_can_end_expr = true;
                i += 1;
            }
            b'[' => {
                if saw_newline_since_expr_end {
                    return false;
                }
                bracket_depth += 1;
                prev_can_end_expr = false;
                i += 1;
            }
            b']' => {
                if bracket_depth == 0 {
                    return false;
                }
                bracket_depth -= 1;
                prev_can_end_expr = true;
                i += 1;
            }
            b'{' => {
                if saw_newline_since_expr_end {
                    return false;
                }
                brace_depth += 1;
                prev_can_end_expr = false;
                i += 1;
            }
            b'}' => {
                if brace_depth == 0 {
                    return false;
                }
                brace_depth -= 1;
                prev_can_end_expr = true;
                i += 1;
            }
            b';' => {
                if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 {
                    let rest = skip_leading_comments_and_ws(&body[i + 1..]);
                    return rest.is_empty();
                }
                prev_can_end_expr = false;
                i += 1;
            }
            b'+' | b'-' if bytes.get(i + 1) == Some(&b) && prev_can_end_expr => {
                // In JS grammar, postfix `++`/`--` cannot cross a newline (ASI inserts `;`).
                if saw_newline_since_expr_end {
                    return false;
                }
                prev_can_end_expr = true;
                i += 2;
            }
            b'.' | b'?' | b':' | b',' | b'+' | b'-' | b'*' | b'%' | b'&' | b'|' | b'^' | b'!'
            | b'~' | b'<' | b'>' | b'=' | b'/' => {
                // Binary/continuation operators allow multiline concise arrow bodies.
                saw_newline_since_expr_end = false;
                prev_can_end_expr = false;
                i += 1;
            }
            _ => {
                if saw_newline_since_expr_end {
                    // A new statement/identifier/literal on the next line after a complete expr.
                    return false;
                }
                if is_ident_start(b) {
                    let start = i;
                    i += 1;
                    while i < bytes.len() && is_ident_continue(bytes[i]) {
                        i += 1;
                    }
                    let word = &body[start..i];
                    prev_can_end_expr = !matches!(
                        word,
                        "return"
                            | "throw"
                            | "typeof"
                            | "void"
                            | "delete"
                            | "await"
                            | "yield"
                            | "new"
                            | "in"
                            | "instanceof"
                            | "of"
                            | "case"
                            | "else"
                    );
                } else {
                    if b.is_ascii_digit() {
                        prev_can_end_expr = true;
                    } else {
                        // Ambiguous byte -> fail safe as multi-statement body.
                        return false;
                    }
                    i += 1;
                }
            }
        }
    }

    paren_depth == 0 && bracket_depth == 0 && brace_depth == 0
}

fn has_single_top_level_function(s: &str) -> bool {
    let Some(paren_start) = s.find('(') else {
        return false;
    };
    let Some(paren_end) = find_matching_delim(s, paren_start, b'(', b')') else {
        return false;
    };
    let after_params = skip_leading_comments_and_ws(&s[paren_end + 1..]);
    if !after_params.starts_with('{') {
        return false;
    }
    let Some(brace_end) = find_matching_delim(after_params, 0, b'{', b'}') else {
        return false;
    };
    let tail = skip_leading_comments_and_ws(&after_params[brace_end + 1..]);
    tail.is_empty() || tail == ";"
}

fn skip_leading_comments_and_ws(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if let Some(rest) = s.strip_prefix("//") {
            if let Some(nl) = rest.find('\n') {
                s = &rest[nl + 1..];
            } else {
                return "";
            }
        } else if let Some(rest) = s.strip_prefix("/*") {
            if let Some(end) = rest.find("*/") {
                s = &rest[end + 2..];
            } else {
                return "";
            }
        } else {
            return s;
        }
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b == b'$'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn skip_quoted_string(bytes: &[u8], start: usize) -> Option<usize> {
    let quote = *bytes.get(start)?;
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = i.checked_add(2)?;
            if i > bytes.len() {
                return None;
            }
            continue;
        }
        if bytes[i] == quote {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn skip_line_comment(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 2;
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    if i < bytes.len() { i + 1 } else { i }
}

fn skip_block_comment(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 2;
    while i + 1 < bytes.len() {
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            return Some(i + 2);
        }
        i += 1;
    }
    None
}

fn skip_regex_literal(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'/') {
        return None;
    }
    let mut i = start + 1;
    let mut in_char_class = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' | b'\r' => return None,
            b'\\' => {
                i += 2;
                if i > bytes.len() {
                    return None;
                }
                continue;
            }
            b'[' => in_char_class = true,
            b']' => in_char_class = false,
            b'/' if !in_char_class => {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                return Some(i);
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn skip_template_literal(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'`') {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => {
                i += 2;
                if i > bytes.len() {
                    return None;
                }
                continue;
            }
            b'`' => return Some(i + 1),
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                i = skip_template_interpolation(bytes, i + 1)?;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn skip_template_interpolation(bytes: &[u8], brace_start: usize) -> Option<usize> {
    if bytes.get(brace_start) != Some(&b'{') {
        return None;
    }
    let mut depth = 1usize;
    let mut i = brace_start + 1;
    let mut prev_can_end_expr = false;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b' ' | b'\t' | b'\r' | b'\n' => {
                i += 1;
                continue;
            }
            b'\'' | b'"' => {
                i = skip_quoted_string(bytes, i)?;
                prev_can_end_expr = true;
                continue;
            }
            b'`' => {
                i = skip_template_literal(bytes, i)?;
                prev_can_end_expr = true;
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i = skip_line_comment(bytes, i);
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = skip_block_comment(bytes, i)?;
                continue;
            }
            b'/' if !prev_can_end_expr => {
                i = skip_regex_literal(bytes, i)?;
                prev_can_end_expr = true;
                continue;
            }
            b'{' => {
                depth += 1;
                prev_can_end_expr = false;
                i += 1;
            }
            b'}' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Some(i);
                }
                prev_can_end_expr = true;
            }
            b')' | b']' => {
                prev_can_end_expr = true;
                i += 1;
            }
            _ => {
                if is_ident_start(b) {
                    let s_idx = i;
                    i += 1;
                    while i < bytes.len() && is_ident_continue(bytes[i]) {
                        i += 1;
                    }
                    let word = std::str::from_utf8(&bytes[s_idx..i]).unwrap_or("");
                    prev_can_end_expr = !matches!(
                        word,
                        "return"
                            | "throw"
                            | "typeof"
                            | "void"
                            | "delete"
                            | "await"
                            | "yield"
                            | "new"
                            | "in"
                            | "instanceof"
                            | "of"
                    );
                } else {
                    prev_can_end_expr = b.is_ascii_digit();
                    i += 1;
                }
            }
        }
    }
    None
}

fn find_matching_delim(s: &str, start: usize, open: u8, close: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(start) != Some(&open) {
        return None;
    }
    let mut depth = 0usize;
    let mut i = start;
    let mut prev_can_end_expr = false;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b' ' | b'\t' | b'\r' | b'\n' => {
                i += 1;
                continue;
            }
            b'\'' | b'"' => {
                i = skip_quoted_string(bytes, i)?;
                prev_can_end_expr = true;
                continue;
            }
            b'`' => {
                i = skip_template_literal(bytes, i)?;
                prev_can_end_expr = true;
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i = skip_line_comment(bytes, i);
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = skip_block_comment(bytes, i)?;
                continue;
            }
            b'/' if !prev_can_end_expr => {
                i = skip_regex_literal(bytes, i)?;
                prev_can_end_expr = true;
                continue;
            }
            _ => {}
        }

        if b == open {
            depth += 1;
            prev_can_end_expr = false;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
            prev_can_end_expr = true;
        } else if is_ident_start(b) {
            let s_idx = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let word = std::str::from_utf8(&bytes[s_idx..i]).unwrap_or("");
            prev_can_end_expr = !matches!(
                word,
                "return"
                    | "throw"
                    | "typeof"
                    | "void"
                    | "delete"
                    | "await"
                    | "yield"
                    | "new"
                    | "in"
                    | "instanceof"
                    | "of"
                    | "case"
                    | "else"
            );
            continue;
        } else {
            prev_can_end_expr = b.is_ascii_digit() || matches!(b, b')' | b']' | b'}');
        }
        i += 1;
    }
    None
}

fn enforce_output_limit(value: JsonValue, max_output_bytes: usize) -> (JsonValue, bool, usize) {
    let serialized = serde_json::to_string(&value).unwrap_or_else(|_| "null".into());
    if serialized.len() <= max_output_bytes {
        let len = serialized.len();
        return (value, false, len);
    }

    let original_bytes = serialized.len();
    let mut preview_budget = max_output_bytes.saturating_sub(128);

    loop {
        let preview = truncate_utf8(&serialized, preview_budget);
        let payload = json!({
            "truncated": true,
            "originalBytes": original_bytes,
            "maxOutputBytes": max_output_bytes,
            "preview": preview,
        });
        let payload_len = serde_json::to_string(&payload)
            .map(|s| s.len())
            .unwrap_or(original_bytes);
        if payload_len <= max_output_bytes || preview_budget == 0 {
            return (payload, true, payload_len);
        }
        let overshoot = payload_len - max_output_bytes;
        preview_budget = preview_budget.saturating_sub(overshoot.max(32));
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn classify_js_error(
    err: rquickjs::Error,
    limits: &ExecLimits,
    state: &SharedState,
    timeout: Duration,
) -> CodeModeError {
    if state.timed_out.load(Ordering::Relaxed) {
        return CodeModeError::Timeout {
            timeout_ms: timeout.as_millis() as u64,
        };
    }
    if state.max_host_calls_hit.load(Ordering::Relaxed) {
        return CodeModeError::MaxHostCallsExceeded {
            limit: limits.max_host_calls,
        };
    }
    if matches!(err, rquickjs::Error::Allocation) {
        return CodeModeError::MemoryLimit {
            limit_bytes: limits.memory_limit_bytes,
        };
    }
    classify_error_message(&err.to_string(), limits, state, timeout)
}

fn lookup_host_error_from_value<'js>(
    lookup: &Function<'js>,
    val: &Value<'js>,
    state: &SharedState,
) -> Option<(String, String)> {
    let token: Option<String> = lookup.call((val.clone(),)).ok()?;
    let token = token?;
    state.last_host_errors.lock().ok()?.get(&token).cloned()
}

fn classify_caught_error<'js>(
    err: CaughtError<'js>,
    host_err_lookup: Option<&Function<'js>>,
    limits: &ExecLimits,
    state: &SharedState,
    timeout: Duration,
) -> CodeModeError {
    if state.timed_out.load(Ordering::SeqCst) {
        return CodeModeError::Timeout {
            timeout_ms: timeout.as_millis() as u64,
        };
    }
    if state.max_host_calls_hit.load(Ordering::Relaxed) {
        return CodeModeError::MaxHostCallsExceeded {
            limit: limits.max_host_calls,
        };
    }
    let message = match err {
        CaughtError::Exception(exc) => {
            if let Some(lookup) = host_err_lookup
                && let Some((op, detail)) =
                    lookup_host_error_from_value(lookup, exc.as_value(), state)
            {
                return CodeModeError::HostError {
                    op,
                    message: detail,
                };
            }
            let ty = exc
                .get::<_, Option<String>>("name")
                .ok()
                .flatten()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| exc.type_name().to_owned());
            let msg = exc.message().unwrap_or_default();
            let stack = exc.stack().unwrap_or_default();
            if !stack.is_empty() && !stack.contains(&msg) {
                format!("{ty}: {msg}\n{stack}")
            } else if !msg.is_empty() {
                format!("{ty}: {msg}")
            } else {
                exc.to_string()
            }
        }
        CaughtError::Value(val) => {
            if let Some(lookup) = host_err_lookup
                && let Some((op, detail)) = lookup_host_error_from_value(lookup, &val, state)
            {
                return CodeModeError::HostError {
                    op,
                    message: detail,
                };
            }
            let ctx = val.ctx().clone();
            format_js_value(&ctx, val)
        }
        CaughtError::Error(e) => {
            if matches!(e, rquickjs::Error::Allocation) {
                return CodeModeError::MemoryLimit {
                    limit_bytes: limits.memory_limit_bytes,
                };
            }
            e.to_string()
        }
    };
    classify_error_message(&message, limits, state, timeout)
}

fn classify_error_message(
    msg: &str,
    limits: &ExecLimits,
    state: &SharedState,
    timeout: Duration,
) -> CodeModeError {
    if state.timed_out.load(Ordering::SeqCst) {
        return CodeModeError::Timeout {
            timeout_ms: timeout.as_millis() as u64,
        };
    }
    if state.max_host_calls_hit.load(Ordering::Relaxed) {
        return CodeModeError::MaxHostCallsExceeded {
            limit: limits.max_host_calls,
        };
    }
    let lower = msg.to_ascii_lowercase();
    // With too little memory left to build an error object, QuickJS throws a bare null.
    if lower == "null" || lower.contains("out of memory") || lower.contains("allocation failed") {
        return CodeModeError::MemoryLimit {
            limit_bytes: limits.memory_limit_bytes,
        };
    }
    if lower.contains("stack overflow") || lower.contains("maximum call stack") {
        return CodeModeError::StackOverflow {
            max_stack_bytes: limits.max_stack_bytes,
        };
    }
    CodeModeError::ScriptError {
        message: msg.to_owned(),
    }
}

fn format_js_value<'js>(ctx: &Ctx<'js>, val: Value<'js>) -> String {
    if let Some(exc) = val.as_exception() {
        let msg = exc.message().unwrap_or_default();
        if !msg.is_empty() {
            let ty = exc
                .get::<_, Option<String>>("name")
                .ok()
                .flatten()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| exc.type_name().to_owned());
            return format!("{ty}: {msg}");
        }
        return exc.to_string();
    }
    if let Some(s) = val.as_string()
        && let Ok(rs) = s.to_string()
    {
        return rs;
    }
    if let Ok(Some(json_str)) = ctx.json_stringify(&val)
        && let Ok(rs) = json_str.to_string()
    {
        return rs;
    }
    format!("{val:?}")
}
