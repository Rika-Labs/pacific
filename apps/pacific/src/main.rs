use pacific_cli::{Engines, Launch};

fn main() -> anyhow::Result<()> {
    if std::env::args().nth(1).as_deref() == Some("--builtin-plugins-digest") {
        println!("{}", pacific_engine::builtin_plugins_digest());
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("mcp-proxy") {
        return pacific_mcp::proxy::run();
    }
    if let Some(result) = pacific_mcp::cli::try_fast_path() {
        return result;
    }
    match pacific_cli::run(pacific_update::current_version(), Engines::InProcess) {
        Launch::Done(result) => result,
        Launch::Engine(command) => pacific_app::run_engine_command(command),
        #[cfg(target_os = "linux")]
        Launch::Appshot => anyhow::bail!("Appshots are the desktop app's: open Pacific and use its shortcut"),
        Launch::Window { .. } => anyhow::bail!(
            "this `pacific` has no window: open the Pacific app, or run `pacific headless` for the engine alone"
        ),
    }
}
