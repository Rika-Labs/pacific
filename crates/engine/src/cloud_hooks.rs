use std::collections::HashSet;
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use pacific_proto::CloudHookLogResult;
use tokio::io::{AsyncBufReadExt, BufReader};

const PIPE_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const LOGIN_PATH_TIMEOUT: Duration = Duration::from_secs(5);

static EXTRA_PATH_DIRS: OnceLock<RwLock<Vec<PathBuf>>> = OnceLock::new();
static RESUME_LOCK: OnceLock<Arc<tokio::sync::Mutex<()>>> = OnceLock::new();

fn extra_path_store() -> &'static RwLock<Vec<PathBuf>> {
    EXTRA_PATH_DIRS.get_or_init(|| RwLock::new(Vec::new()))
}

fn resume_lock() -> Arc<tokio::sync::Mutex<()>> {
    RESUME_LOCK
        .get_or_init(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Prepends safe directories (such as Boat's pre-installed CLI dirs) to the
/// in-process augmented `PATH` without mutating process-global env via `unsafe set_var`.
pub fn prepend_extra_path_dirs(dirs: &[PathBuf]) {
    if dirs.is_empty() {
        return;
    }
    let mut store = extra_path_store()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut prepend = Vec::new();
    for dir in dirs {
        let raw = dir.to_string_lossy();
        if is_safe_path_dir(&raw) && !store.contains(dir) && !prepend.contains(dir) {
            prepend.push(dir.clone());
        }
    }
    if !prepend.is_empty() {
        prepend.append(&mut *store);
        *store = prepend;
    }
}

/// Returns the process `PATH` augmented with safe directories discovered after `.agents/setup`,
/// without mutating global process environment via `unsafe set_var`.
pub fn augmented_path() -> OsString {
    let extra = extra_path_store()
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let current = std::env::var_os("PATH").unwrap_or_default();
    if extra.is_empty() {
        return current;
    }
    let existing: Vec<PathBuf> = std::env::split_paths(&current).collect();
    let mut merged: Vec<PathBuf> = extra
        .into_iter()
        .filter(|dir| !existing.contains(dir))
        .collect();
    merged.extend(existing);
    std::env::join_paths(merged).unwrap_or(current)
}

pub const DEFAULT_SETUP_TIMEOUT: Duration = Duration::from_secs(20 * 60);
pub const DEFAULT_RESUME_BLOCK_BUDGET: Duration = Duration::from_secs(10);
pub const RESUME_CHIP_THRESHOLD: Duration = Duration::from_millis(500);
pub const DEFAULT_LOG_MAX_BYTES: usize = 64 * 1024;
pub const MAX_LOG_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeKind {
    Initial,
    Warm,
    Cold,
}

impl WakeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            WakeKind::Initial => "initial",
            WakeKind::Warm => "warm",
            WakeKind::Cold => "cold",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SetupOpts {
    pub prewarm: bool,
    pub chat_id: Option<String>,
    pub timeout: Duration,
}

impl Default for SetupOpts {
    fn default() -> Self {
        Self {
            prewarm: false,
            chat_id: None,
            timeout: DEFAULT_SETUP_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResumeOpts {
    pub chat_id: Option<String>,
    pub wake_kind: WakeKind,
    pub block_budget: Duration,
}

impl Default for ResumeOpts {
    fn default() -> Self {
        Self {
            chat_id: None,
            wake_kind: WakeKind::Initial,
            block_budget: DEFAULT_RESUME_BLOCK_BUDGET,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookOutcome {
    Skipped,
    Succeeded {
        log_path: PathBuf,
        duration: Duration,
    },
    Failed {
        exit_code: Option<i32>,
        timed_out: bool,
        log_path: PathBuf,
        duration: Duration,
    },
    Backgrounded {
        log_path: PathBuf,
    },
}

pub fn hook_path(repo_root: &Path, hook: &str) -> PathBuf {
    repo_root.join(".agents").join(hook)
}

pub fn is_executable(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn logs_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("logs")
}

fn log_path_for(data_dir: &Path, hook: &str) -> PathBuf {
    logs_dir(data_dir).join(format!("{hook}.log"))
}

fn sanitize_hook_name(hook: &str) -> Option<&'static str> {
    match hook.trim() {
        "setup" => Some("setup"),
        "resume" => Some("resume"),
        _ => None,
    }
}

fn apply_common_env(cmd: &mut tokio::process::Command, chat_id: Option<&str>) {
    cmd.env("PACIFIC_CLOUD", "1");
    cmd.env("PATH", augmented_path());
    if let Some(chat_id) = chat_id.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.env("PACIFIC_CHAT_ID", chat_id);
    }
    // Strictly never expose AMP_ORB compatibility aliases.
    cmd.env_remove("AMP_ORB");
    for (key, _) in std::env::vars() {
        if key.starts_with("AMP_ORB_") {
            cmd.env_remove(key);
        }
    }
}

async fn probe_login_path() -> Option<String> {
    #[cfg(unix)]
    {
        let fut = tokio::process::Command::new("sh")
            .args(["-lc", "printf %s \"$PATH\""])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output();
        let out = tokio::time::timeout(LOGIN_PATH_TIMEOUT, fut)
            .await
            .ok()?
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8(out.stdout).ok()?;
        (!text.trim().is_empty()).then_some(text)
    }
    #[cfg(not(unix))]
    {
        std::env::var("PATH").ok()
    }
}

fn is_safe_path_dir(entry: &str) -> bool {
    if entry.is_empty()
        || entry.contains('\n')
        || entry.contains('\r')
        || entry.contains(':')
        || entry.contains('\0')
    {
        return false;
    }
    let path = Path::new(entry);
    if !path.is_absolute() {
        return false;
    }
    // Skip world-writable temp/shm directories and relative markers.
    if entry == "."
        || entry == "/tmp"
        || entry.starts_with("/tmp/")
        || entry == "/var/tmp"
        || entry.starts_with("/var/tmp/")
        || entry == "/dev/shm"
        || entry.starts_with("/dev/shm/")
    {
        return false;
    }
    true
}

fn diff_path_dirs(before: &str, after: &str) -> Vec<String> {
    let seen: HashSet<&str> = before.split(':').filter(|s| !s.is_empty()).collect();
    let mut added = Vec::new();
    let mut added_seen = HashSet::new();
    for entry in after.split(':').filter(|s| !s.is_empty()) {
        if is_safe_path_dir(entry) && !seen.contains(entry) && added_seen.insert(entry) {
            added.push(entry.to_string());
        }
    }
    added
}

fn shell_quote_single(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

fn persist_added_path(added: &[String], data_dir: &Path) {
    let safe: Vec<String> = added
        .iter()
        .filter(|e| is_safe_path_dir(e))
        .cloned()
        .collect();
    if safe.is_empty() {
        return;
    }
    let joined = safe.join(":");
    let script = format!(
        "# Generated by Pacific after .agents/setup\nexport PATH={}\"$PATH\"\n",
        shell_quote_single(&format!("{joined}:"))
    );

    // Best-effort write to /etc/profile.d/pacific-agents-path.sh (0o644);
    // fall back to data_dir/agents-path.sh (0o600).
    let system_path = Path::new("/etc/profile.d/pacific-agents-path.sh");
    let wrote_system = write_script_with_mode(system_path, &script, 0o644).is_ok();
    if !wrote_system {
        let fallback = data_dir.join("agents-path.sh");
        if let Some(parent) = fallback.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(err) = write_script_with_mode(&fallback, &script, 0o600) {
            tracing::warn!(error = %err, "cloud_hooks: could not persist added PATH dirs");
        }
    }

    // Store discovered dirs safely in-process without calling unsafe env::set_var.
    let mut store = extra_path_store()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for entry in safe {
        let pb = PathBuf::from(entry);
        if !store.contains(&pb) {
            store.push(pb);
        }
    }
}

#[cfg(unix)]
fn kill_process_group(pid: u32, signal: libc::c_int) {
    let pgid = -(pid as libc::pid_t);
    if pgid < 0 {
        unsafe {
            libc::kill(pgid, signal);
        }
    }
}

#[cfg(unix)]
async fn terminate_process_group(pid: u32) {
    kill_process_group(pid, libc::SIGTERM);
    tokio::time::sleep(Duration::from_millis(200)).await;
    kill_process_group(pid, libc::SIGKILL);
}

#[cfg(not(unix))]
async fn terminate_process_group(_pid: u32) {}

fn write_script_with_mode(path: &Path, content: &str, mode: u32) -> std::io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode).custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(mode));
    }
    file.write_all(content.as_bytes())
}

fn open_replaced_log(data_dir: &Path, hook: &str) -> (PathBuf, Option<std::fs::File>) {
    let path = log_path_for(data_dir, hook);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(&path).ok();
    #[cfg(unix)]
    if let Some(ref f) = file {
        use std::os::unix::fs::PermissionsExt;
        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    (path, file)
}

fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs >= 60 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else if secs >= 1 {
        format!("{:.1}s", d.as_secs_f64())
    } else {
        format!("{}ms", d.as_millis())
    }
}

pub async fn run_setup(repo_root: &Path, data_dir: &Path, opts: SetupOpts) -> HookOutcome {
    let script = hook_path(repo_root, "setup");
    if !is_executable(&script) {
        return HookOutcome::Skipped;
    }

    let (log_path, mut log_file) = open_replaced_log(data_dir, "setup");
    let step_idx = crate::runner::begin_step(
        "setup",
        "Running .agents/setup".into(),
        Some(".agents/setup".into()),
    );
    let path_before = probe_login_path().await.unwrap_or_default();
    let started = Instant::now();

    let mut cmd = tokio::process::Command::new(&script);
    cmd.current_dir(repo_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_common_env(&mut cmd, opts.chat_id.as_deref());
    if opts.prewarm {
        cmd.env("PACIFIC_CLOUD_PREWARM", "1");
    } else {
        cmd.env_remove("PACIFIC_CLOUD_PREWARM");
    }
    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            let msg = format!("Couldn't start .agents/setup: {err}");
            if let Some(f) = log_file.as_mut() {
                let _ = writeln!(f, "{msg}");
            }
            crate::runner::finish_step(
                step_idx,
                "Couldn't run .agents/setup".into(),
                Some(format!("{err} (log: {})", log_path.display())),
                false,
            );
            return HookOutcome::Failed {
                exit_code: None,
                timed_out: false,
                log_path,
                duration: started.elapsed(),
            };
        }
    };

    let pid = child.id();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    let pump_out = stdout.map(|out| {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(out).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = tx.send(line);
            }
        })
    });
    let pump_err = stderr.map(|err| {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(err).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = tx.send(line);
            }
        })
    });
    drop(tx);

    let log_writer = tokio::spawn(async move {
        let mut last_update = Instant::now() - Duration::from_secs(1);
        while let Some(line) = rx.recv().await {
            if let Some(f) = log_file.as_mut() {
                let _ = writeln!(f, "{line}");
                let _ = f.flush();
            }
            let trimmed = line.trim();
            if !trimmed.is_empty() && last_update.elapsed() >= Duration::from_millis(400) {
                let summary: String = trimmed.chars().take(120).collect();
                crate::runner::progress_step(step_idx, format!("Running .agents/setup — {summary}"));
                last_update = Instant::now();
            }
        }
    });

    #[cfg(unix)]
    let (timed_out, exit_code) = {
        let leader_pid = pid;
        let wait_fut = async move {
            if let Some(p) = leader_pid {
                tokio::task::spawn_blocking(move || unsafe {
                    loop {
                        let mut info: libc::siginfo_t = std::mem::zeroed();
                        let rc = libc::waitid(
                            libc::P_PID,
                            p as libc::id_t,
                            &mut info,
                            libc::WEXITED | libc::WNOWAIT,
                        );
                        if rc == -1
                            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
                        {
                            continue;
                        }
                        return rc;
                    }
                })
                .await
                .unwrap_or(-1)
            } else {
                -1
            }
        };
        match tokio::time::timeout(opts.timeout, wait_fut).await {
            Ok(rc) => {
                // Only terminate -pgid when waitid succeeded (leader exited and is still
                // unreaped via WNOWAIT), so killing -pgid cannot race PID reuse.
                if rc == 0
                    && let Some(pid) = pid
                {
                    terminate_process_group(pid).await;
                }
                let code = match child.wait().await {
                    Ok(status) => status.code(),
                    Err(err) => {
                        tracing::warn!(error = %err, "cloud_hooks: waiting on .agents/setup failed");
                        None
                    }
                };
                (false, code)
            }
            Err(_) => {
                // Terminate the process group BEFORE reaping the leader to avoid PID reuse races.
                if let Some(pid) = pid {
                    terminate_process_group(pid).await;
                }
                let _ = child.wait().await;
                (true, None)
            }
        }
    };
    #[cfg(not(unix))]
    let (timed_out, exit_code) = match tokio::time::timeout(opts.timeout, child.wait()).await {
        Ok(Ok(status)) => (false, status.code()),
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "cloud_hooks: waiting on .agents/setup failed");
            (false, None)
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            (true, None)
        }
    };

    // Bound stdout/stderr draining so a grandchild keeping inherited pipes open cannot hang forever.
    if let Some(t) = pump_out {
        let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, t).await;
    }
    if let Some(t) = pump_err {
        let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, t).await;
    }
    let _ = tokio::time::timeout(PIPE_DRAIN_TIMEOUT, log_writer).await;

    let path_after = probe_login_path().await.unwrap_or_default();
    let added = diff_path_dirs(&path_before, &path_after);
    persist_added_path(&added, data_dir);

    let duration = started.elapsed();
    if !timed_out && exit_code == Some(0) {
        crate::runner::finish_step(
            step_idx,
            "Ran .agents/setup".into(),
            Some(format!("in {}", format_duration(duration))),
            true,
        );
        HookOutcome::Succeeded { log_path, duration }
    } else {
        let detail = if timed_out {
            format!(
                "timed out after {} — see {}",
                format_duration(duration),
                log_path.display()
            )
        } else {
            format!(
                "exited with code {} — see {}",
                exit_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "unknown".into()),
                log_path.display()
            )
        };
        tracing::warn!(%detail, "cloud_hooks: .agents/setup failed; continuing session start");
        crate::runner::finish_step(
            step_idx,
            ".agents/setup failed".into(),
            Some(detail),
            false,
        );
        HookOutcome::Failed {
            exit_code,
            timed_out,
            log_path,
            duration,
        }
    }
}

pub async fn run_resume(repo_root: &Path, data_dir: &Path, opts: ResumeOpts) -> HookOutcome {
    let lock = resume_lock();
    let resume_guard = match lock.try_lock_owned() {
        Ok(guard) => guard,
        Err(_) => {
            tracing::debug!("cloud_hooks: .agents/resume already running; coalescing");
            return HookOutcome::Backgrounded {
                log_path: log_path_for(data_dir, "resume"),
            };
        }
    };
    let script = hook_path(repo_root, "resume");
    if !is_executable(&script) {
        return HookOutcome::Skipped;
    }

    let (log_path, log_file) = open_replaced_log(data_dir, "resume");
    let started = Instant::now();

    let mut cmd = tokio::process::Command::new(&script);
    cmd.current_dir(repo_root)
        .stdin(Stdio::null())
        .env("PACIFIC_WAKE_KIND", opts.wake_kind.as_str());
    apply_common_env(&mut cmd, opts.chat_id.as_deref());
    cmd.env_remove("PACIFIC_CLOUD_PREWARM");

    if let Some(file) = log_file {
        if let Ok(err_file) = file.try_clone() {
            cmd.stdout(Stdio::from(file));
            cmd.stderr(Stdio::from(err_file));
        } else {
            cmd.stdout(Stdio::from(file));
            cmd.stderr(Stdio::null());
        }
    } else {
        cmd.stdout(Stdio::null()).stderr(Stdio::null());
    }

    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            let duration = started.elapsed();
            let idx = crate::runner::begin_step(
                "resume",
                "Couldn't run .agents/resume".into(),
                Some(".agents/resume".into()),
            );
            crate::runner::finish_step(
                idx,
                "Couldn't run .agents/resume".into(),
                Some(format!("{err} (log: {})", log_path.display())),
                false,
            );
            return HookOutcome::Failed {
                exit_code: None,
                timed_out: false,
                log_path,
                duration,
            };
        }
    };

    match tokio::time::timeout(opts.block_budget, child.wait()).await {
        Ok(Ok(status)) => {
            let duration = started.elapsed();
            let code = status.code();
            let ok = status.success();
            if duration > RESUME_CHIP_THRESHOLD || !ok {
                let idx = crate::runner::begin_step(
                    "resume",
                    "Running .agents/resume".into(),
                    Some(".agents/resume".into()),
                );
                if ok {
                    crate::runner::finish_step(
                        idx,
                        "Ran .agents/resume".into(),
                        Some(format!("in {}", format_duration(duration))),
                        true,
                    );
                } else {
                    crate::runner::finish_step(
                        idx,
                        ".agents/resume failed".into(),
                        Some(format!(
                            "exited with code {} — see {}",
                            code.map(|c| c.to_string())
                                .unwrap_or_else(|| "unknown".into()),
                            log_path.display()
                        )),
                        false,
                    );
                }
            }
            if ok {
                HookOutcome::Succeeded { log_path, duration }
            } else {
                HookOutcome::Failed {
                    exit_code: code,
                    timed_out: false,
                    log_path,
                    duration,
                }
            }
        }
        Ok(Err(err)) => {
            let duration = started.elapsed();
            let idx = crate::runner::begin_step(
                "resume",
                "Running .agents/resume".into(),
                Some(".agents/resume".into()),
            );
            crate::runner::finish_step(
                idx,
                ".agents/resume failed".into(),
                Some(format!("{err} — see {}", log_path.display())),
                false,
            );
            HookOutcome::Failed {
                exit_code: None,
                timed_out: false,
                log_path,
                duration,
            }
        }
        Err(_) => {
            // Detach and let .agents/resume keep running in the background (do NOT kill it!).
            let idx = crate::runner::begin_step(
                "resume",
                "Running .agents/resume".into(),
                Some(".agents/resume".into()),
            );
            crate::runner::finish_step(
                idx,
                ".agents/resume continuing in background".into(),
                Some(format!(
                    "still running after {} — see {}",
                    format_duration(opts.block_budget),
                    log_path.display()
                )),
                true,
            );
            let bg_log = log_path.clone();
            tokio::spawn(async move {
                let _resume_guard = resume_guard;
                match child.wait().await {
                    Ok(status) if status.success() => {
                        tracing::info!(log = %bg_log.display(), "cloud_hooks: background .agents/resume finished");
                    }
                    Ok(status) => {
                        tracing::warn!(
                            code = ?status.code(),
                            log = %bg_log.display(),
                            "cloud_hooks: background .agents/resume exited non-zero"
                        );
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "cloud_hooks: background .agents/resume wait failed");
                    }
                }
            });
            HookOutcome::Backgrounded { log_path }
        }
    }
}

pub fn read_hook_log(data_dir: &Path, hook: &str, max_bytes: usize) -> CloudHookLogResult {
    let Some(sanitized) = sanitize_hook_name(hook) else {
        return CloudHookLogResult {
            hook: String::new(),
            path: String::new(),
            content: String::new(),
            exists: false,
        };
    };
    let path = log_path_for(data_dir, sanitized);
    let path_str = path.to_string_lossy().into_owned();
    let cap = if max_bytes == 0 {
        DEFAULT_LOG_MAX_BYTES
    } else {
        max_bytes.min(MAX_LOG_BYTES)
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return CloudHookLogResult {
            hook: sanitized.into(),
            path: path_str,
            content: String::new(),
            exists: false,
        };
    };
    let slice = if bytes.len() > cap {
        &bytes[bytes.len() - cap..]
    } else {
        &bytes[..]
    };
    CloudHookLogResult {
        hook: sanitized.into(),
        path: path_str,
        content: String::from_utf8_lossy(slice).into_owned(),
        exists: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn write_script(path: &Path, body: &str, executable: bool) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
        let mode = if executable { 0o755 } else { 0o644 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn diff_path_dirs_finds_only_new_entries_in_order() {
        let added = diff_path_dirs(
            "/usr/bin:/bin",
            "/opt/mise/bin:/usr/bin:/root/.cargo/bin:/opt/mise/bin:.:/tmp/evil:/dev/shm:/dev/shm/bin:/bad\nline",
        );
        assert_eq!(added, vec!["/opt/mise/bin", "/root/.cargo/bin"]);
    }

    #[cfg(unix)]
    #[test]
    fn hook_logs_are_created_with_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (path, file) = open_replaced_log(dir.path(), "setup");
        assert!(file.is_some());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn read_hook_log_sanitizes_hook_name_and_truncates_tail() {
        let dir = tempfile::tempdir().unwrap();
        let bad = read_hook_log(dir.path(), "../secret", 1024);
        assert!(!bad.exists);
        assert!(bad.hook.is_empty());

        let log = log_path_for(dir.path(), "setup");
        std::fs::create_dir_all(log.parent().unwrap()).unwrap();
        std::fs::write(&log, "0123456789abcdef").unwrap();

        let res = read_hook_log(dir.path(), "setup", 6);
        assert!(res.exists);
        assert_eq!(res.hook, "setup");
        assert_eq!(res.content, "abcdef");

        let missing = read_hook_log(dir.path(), "resume", 1024);
        assert!(!missing.exists);
        assert_eq!(missing.hook, "resume");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn missing_or_non_executable_hooks_are_skipped() {
        let _guard = crate::runner::lock_setup_for_test().await;
        let repo = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();

        assert_eq!(
            run_setup(repo.path(), data.path(), SetupOpts::default()).await,
            HookOutcome::Skipped
        );
        write_script(&repo.path().join(".agents/setup"), "#!/bin/sh\necho hi\n", false);
        assert_eq!(
            run_setup(repo.path(), data.path(), SetupOpts::default()).await,
            HookOutcome::Skipped
        );
        assert_eq!(
            run_resume(repo.path(), data.path(), ResumeOpts::default()).await,
            HookOutcome::Skipped
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn setup_sets_pacific_env_removes_amp_orb_and_writes_log() {
        let _guard = crate::runner::lock_setup_for_test().await;
        let repo = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        write_script(
            &repo.path().join(".agents/setup"),
            "#!/bin/sh\necho \"CLOUD=$PACIFIC_CLOUD PREWARM=$PACIFIC_CLOUD_PREWARM CHAT=$PACIFIC_CHAT_ID AMP=${AMP_ORB:-unset}\"\n",
            true,
        );

        let outcome = run_setup(
            repo.path(),
            data.path(),
            SetupOpts {
                prewarm: true,
                chat_id: Some("chat-42".into()),
                timeout: Duration::from_secs(10),
            },
        )
        .await;
        assert!(matches!(outcome, HookOutcome::Succeeded { .. }), "{outcome:?}");

        let log = read_hook_log(data.path(), "setup", 0);
        assert!(log.exists);
        assert!(log.content.contains("CLOUD=1"), "{}", log.content);
        assert!(log.content.contains("PREWARM=1"), "{}", log.content);
        assert!(log.content.contains("CHAT=chat-42"), "{}", log.content);
        assert!(log.content.contains("AMP=unset"), "{}", log.content);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn setup_failure_and_timeout_degrade_gracefully_and_kill_stray_children() {
        let _guard = crate::runner::lock_setup_for_test().await;
        let repo = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();

        write_script(
            &repo.path().join(".agents/setup"),
            "#!/bin/sh\necho boom >&2\nexit 7\n",
            true,
        );
        let outcome = run_setup(repo.path(), data.path(), SetupOpts::default()).await;
        assert!(
            matches!(
                outcome,
                HookOutcome::Failed {
                    exit_code: Some(7),
                    timed_out: false,
                    ..
                }
            ),
            "{outcome:?}"
        );
        let log = read_hook_log(data.path(), "setup", 0);
        assert!(log.content.contains("boom"), "{}", log.content);

        // Spawn a background child process in the group and time out.
        let pidfile = data.path().join("stray.pid");
        write_script(
            &repo.path().join(".agents/setup"),
            &format!("#!/bin/sh\nsleep 30 &\necho $! > '{}'\nwait\n", pidfile.display()),
            true,
        );
        let timed = run_setup(
            repo.path(),
            data.path(),
            SetupOpts {
                timeout: Duration::from_millis(250),
                ..SetupOpts::default()
            },
        )
        .await;
        assert!(
            matches!(timed, HookOutcome::Failed { timed_out: true, .. }),
            "{timed:?}"
        );
        if let Ok(pid_str) = std::fs::read_to_string(&pidfile)
            && let Ok(pid) = pid_str.trim().parse::<libc::pid_t>()
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let alive = unsafe { libc::kill(pid, 0) } == 0;
            assert!(!alive, "stray child pid {pid} must be terminated");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn resume_backgrounds_after_budget_without_killing_and_sets_wake_kind() {
        let _guard = crate::runner::lock_setup_for_test().await;
        let repo = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let marker = data.path().join("finished.txt");
        write_script(
            &repo.path().join(".agents/resume"),
            &format!(
                "#!/bin/sh\necho \"KIND=$PACIFIC_WAKE_KIND CHAT=$PACIFIC_CHAT_ID AMP=${{AMP_ORB:-unset}}\"\nsleep 0.4\necho done > '{}'\n",
                marker.display()
            ),
            true,
        );

        let started = Instant::now();
        let outcome = run_resume(
            repo.path(),
            data.path(),
            ResumeOpts {
                chat_id: Some("chat-9".into()),
                wake_kind: WakeKind::Warm,
                block_budget: Duration::from_millis(100),
            },
        )
        .await;
        assert!(matches!(outcome, HookOutcome::Backgrounded { .. }), "{outcome:?}");
        assert!(started.elapsed() < Duration::from_millis(350));

        // Child must continue finishing in background.
        let deadline = Instant::now() + Duration::from_secs(10);
        while std::fs::read_to_string(&marker).unwrap_or_default().trim() != "done" {
            assert!(Instant::now() < deadline, "the backgrounded hook never finished");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let log = read_hook_log(data.path(), "resume", 0);
        assert!(log.content.contains("KIND=warm"), "{}", log.content);
        assert!(log.content.contains("CHAT=chat-9"), "{}", log.content);
        assert!(log.content.contains("AMP=unset"), "{}", log.content);
    }
}
