#![cfg_attr(windows, windows_subsystem = "windows")]

use pacific_cli::{Engines, Launch};

fn main() -> anyhow::Result<()> {
    if let Some(result) = pacific_mcp::cli::try_fast_path() {
        return result;
    }
    match std::env::args().nth(1).as_deref() {
        Some("--noop-browser") => Ok(()),
        Some("mcp-proxy") => pacific_mcp::proxy::run(),
        Some("--version" | "-V") => {
            println!("pacific-engine {}", pacific_update::current_version());
            Ok(())
        }
        Some("--build-id") => {
            println!("{}", pacific_engine::build_id());
            Ok(())
        }
        Some("--builtin-plugins-digest") => {
            println!("{}", pacific_engine::builtin_plugins_digest());
            Ok(())
        }
        None => pacific_app::background::run(),
        Some(_) => match pacific_cli::run(pacific_update::current_version(), Engines::InProcess) {
            Launch::Done(result) => result,
            Launch::Engine(command) => pacific_app::run_engine_command(command),
            Launch::Window { .. } => {
                anyhow::bail!("pacific-engine has no window: open the Pacific app")
            }
            #[cfg(target_os = "linux")]
            Launch::Appshot => anyhow::bail!("pacific-engine has no window: open the Pacific app"),
        },
    }
}
