#[cfg(target_os = "macos")]
pub mod allocator;
pub mod auth_cli;
pub mod background;
pub mod crash;
pub mod engine_commands;
pub mod ipc_cli;
pub mod mcp_cli;
pub mod plugin_cli;

pub use engine_commands::run_engine_command;
pub use pacific_cli::{
    DEFAULT_EDGE_URL, DEFAULT_WORKOS_CLIENT_ID, edge_url_from_env, init_logging,
    long_running_setup, open_log_file, paths, workos_client_id_from_env,
};

#[cfg(target_os = "macos")]
#[global_allocator]
static ALLOC: allocator::Allocator = allocator::Allocator;

pub fn engine_config_from_env() -> pacific_engine::EngineConfig {
    #[cfg(target_os = "macos")]
    pacific_engine::heap::set_trim(allocator::trim);
    let edge_token = std::env::var("PACIFIC_EDGE_TOKEN").ok();
    pacific_engine::EngineConfig {
        data_dir: paths::data_dir(),
        edge_url: edge_url_from_env(),
        ipc_port: pacific_cli::ipc_port_from_env(),
        default_harness: harness_from_env(),
        org_id: std::env::var("PACIFIC_ORG_ID").ok(),
        workos_client_id: workos_client_id_from_env(&edge_token),
        edge_token,
    }
}

pub fn harness_from_env() -> pacific_engine::HarnessId {
    match std::env::var("PACIFIC_HARNESS").as_deref().map(str::trim) {
        Ok("mock") => pacific_engine::HarnessId::Mock,
        Ok("codex") => pacific_engine::HarnessId::Codex,
        Ok("cursor") => pacific_engine::HarnessId::Cursor,
        Ok("devin") => pacific_engine::HarnessId::Devin,
        Ok("grok") => pacific_engine::HarnessId::Grok,
        Ok("hermes") => pacific_engine::HarnessId::Hermes,
        Ok("pi") => pacific_engine::HarnessId::Pi,
        Ok("omp") => pacific_engine::HarnessId::Omp,
        Ok("antigravity") => pacific_engine::HarnessId::Antigravity,
        Ok("muse") => pacific_engine::HarnessId::Muse,
        _ => pacific_engine::HarnessId::ClaudeCode,
    }
}

pub fn run_mcp() -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let mut config = pacific_mcp::McpConfig::from_env();
    config.data_dir.get_or_insert_with(paths::data_dir);
    runtime.block_on(pacific_mcp::run(config))
}
