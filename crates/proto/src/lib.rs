/// The folder under the home directory that holds this app's data. Pacific has its own on a
/// Mac, so it runs beside the official Zeron. Linux (Cloud machines) keeps upstream's, which
/// the Cloud installer (edge/src/cloud/install-script.ts) names.
pub const HOME_FOLDER: &str = if cfg!(target_os = "macos") { ".pacific" } else { ".zeron" };

pub mod agent;
pub mod agent_messages;
pub mod attachment_mentions;
pub mod chat_mentions;
pub mod delegation;
pub mod change_request_assessment;
pub mod cloud;
pub mod device_paths;
pub mod entities;
pub mod annotation;
pub mod file_mentions;
pub mod invocation;
pub mod mcp;
pub mod motion;
pub mod plan_usage;
pub mod preview;
pub mod program_status;
pub mod projectless;
pub mod redact;
pub mod relay_gen;
pub mod providers;
pub mod run_errors;
pub mod sidebar_pins;
pub mod view;
pub mod voice;
pub mod workspace;

pub use agent::*;
pub use cloud::*;
pub use delegation::{
    CohortDisposition, CompletionWake, DelegatedInput, DelegatedStatus, DelegatedTask, DelegatedTaskView,
    DelegationBaseline, DelegationMode, DeliveryState, WakeItem, WakeKind, WakeNotice,
};
pub use entities::*;
pub use mcp::*;
pub use preview::*;
pub use program_status::*;
pub use sidebar_pins::*;
pub use workspace::*;

pub fn version_triple(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.trim().splitn(3, '.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next()?.parse().ok()?;
    let patch = parts.next()?;
    let patch: u64 = patch
        .split(['-', '+'])
        .next()
        .unwrap_or(patch)
        .parse()
        .ok()?;
    Some((major, minor, patch))
}
