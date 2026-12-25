//! Sandboxed QuickJS Code Mode / RLM runtime for Pacific.
//!
//! Exposes a constrained async JavaScript environment with:
//! - typed `pacific` (and alias `tools`) host SDK bridging to [`CodeModeHost`],
//! - strict wall-clock, memory, stack, host-call, output, and log limits,
//! - zero filesystem, network, env, process, or native module access,
//! - durable idempotent `pacific.workflow.step(key, input, fn)` caching.

pub mod runtime;
pub mod sdk;
pub mod workflow;

#[cfg(test)]
mod tests;

pub use runtime::{
    CodeModeRuntime, DEFAULT_MAX_HOST_CALLS, DEFAULT_MAX_LOG_BYTES, DEFAULT_MAX_OUTPUT_BYTES,
    DEFAULT_MAX_STACK_BYTES, DEFAULT_MEMORY_LIMIT_BYTES, DEFAULT_TIMEOUT, ExecLimits, ExecMetrics,
    ExecRequest, ExecResult, MAX_TIMEOUT, normalize_script,
};
pub use sdk::{SUPPORTED_OPS, is_supported_op, sdk_type_definitions};
pub use workflow::{
    WorkflowCache, WorkflowEntry, canonical_json, canonical_sha256, canonicalize_value,
    validate_run_id,
};

/// Host callback interface invoked by the sandboxed `pacific` JS SDK.
#[async_trait::async_trait]
pub trait CodeModeHost: Send + Sync {
    async fn invoke(&self, op: &str, args: serde_json::Value) -> Result<serde_json::Value, String>;
}

/// Errors produced by Code Mode execution or workflow caching.
#[derive(Debug, thiserror::Error)]
pub enum CodeModeError {
    #[error("codemode execution timed out after {timeout_ms}ms")]
    Timeout { timeout_ms: u64 },

    #[error("codemode memory limit exceeded ({limit_bytes} bytes)")]
    MemoryLimit { limit_bytes: usize },

    #[error("codemode call stack limit exceeded ({max_stack_bytes} bytes)")]
    StackOverflow { max_stack_bytes: usize },

    #[error("codemode exceeded maximum host calls limit ({limit})")]
    MaxHostCallsExceeded { limit: usize },

    #[error("invalid run_id '{run_id}': {reason}")]
    InvalidRunId { run_id: String, reason: String },

    #[error("unsupported codemode op '{op}'")]
    InvalidOp { op: String },

    #[error("codemode script error: {message}")]
    ScriptError { message: String },

    #[error("codemode host error in '{op}': {message}")]
    HostError { op: String, message: String },

    #[error("codemode I/O error: {0}")]
    Io(String),

    #[error("codemode runtime error: {0}")]
    Runtime(String),
}
