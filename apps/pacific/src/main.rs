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
    if let Some(result) = try_sleep_wake_cli() {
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

fn try_sleep_wake_cli() -> Option<anyhow::Result<()>> {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1)?.as_str();
    if cmd != "quiesce" && cmd != "wake" {
        return None;
    }
    let rest = &args[2..];
    if cmd == "quiesce" && rest.is_empty() {
        // Let clap handle plain `pacific quiesce` (including --help).
        return None;
    }
    if rest.iter().any(|a| a == "-h" || a == "--help") {
        if cmd == "quiesce" {
            return None;
        }
        println!("Usage: pacific wake [--abort-sleep]");
        return Some(Ok(()));
    }
    let config = pacific_app::engine_config_from_env();
    let mut park = false;
    let mut force_checkpoint = false;
    let mut abort_sleep = false;
    for arg in rest {
        match (cmd, arg.as_str()) {
            ("quiesce", "--park") => park = true,
            ("quiesce", "--force-checkpoint") => force_checkpoint = true,
            ("wake", "--abort-sleep") => abort_sleep = true,
            _ => return Some(Err(anyhow::anyhow!("unknown flag for `pacific {cmd}`: {arg}"))),
        }
    }
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(err) => return Some(Err(err.into())),
    };
    Some(match cmd {
        "quiesce" => runtime.block_on(pacific_app::ipc_cli::quiesce_cli_opts(
            config.ipc_port,
            &config.data_dir,
            park,
            force_checkpoint,
        )),
        "wake" => runtime.block_on(pacific_app::ipc_cli::wake_cli(
            config.ipc_port,
            &config.data_dir,
            abort_sleep,
        )),
        _ => unreachable!(),
    })
}
