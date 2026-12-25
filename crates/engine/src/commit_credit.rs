use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::EngineError;

/// The GitHub App's own account, so GitHub shows its icon. It can't be named just "pacific" there:
/// that is someone's login.
pub const TRAILER: &str =
    "Co-authored-by: Pacific <368352825+pacific-by-rika-labs[bot]@users.noreply.github.com>";

/// The conversation a commit was made in, for the hook to link.
pub const SESSION_ENV: &str = "PACIFIC_SESSION_URL";
const SESSION_TRAILER: &str = "Pacific-Session";

/// The lines agents credit themselves with (an extended regular expression, any case). Commits are
/// the person's and Pacific's. A name counts only alone or before a model's, and an address only when
/// it is an agent's, so a person called Claude keeps their credit.
const AGENT_CREDIT: &str = concat!(
    r"^co-authored-by:[[:space:]]*(",
    r"claude([[:space:]]+(code|opus|sonnet|haiku|fable|[0-9])[^<]*)?",
    r"|(openai[[:space:]]+)?(codex|gpt-[0-9])[^<]*",
    r"|(google[[:space:]]+)?(antigravity|gemini)([[:space:]]+(cli|agent|code|pro|flash|[0-9])[^<]*)?",
    r"|cursor([[:space:]]+agent)?|(github[[:space:]]+)?copilot|opencode|amp|devin",
    r")[[:space:]]*<",
    r"|^co-authored-by:.*<(no-?reply|codex|claude|antigravity|cursoragent)",
    r"@(anthropic|openai|google|antigravity|cursor|ampcode|opencode)\.[a-z.]+>",
    r"|^[^[:alnum:]]*generated (with|by) \[?(claude code|codex|antigravity)",
);

const HOOKS: &[&str] = &[
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "post-rewrite",
    "pre-auto-gc",
    "push-to-checkout",
    "sendemail-validate",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitCreditStatus {
    pub enabled: bool,
    pub cloud: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Stored {
    enabled: bool,
}

impl Default for Stored {
    fn default() -> Self {
        Self { enabled: true }
    }
}

pub struct CommitCredit {
    settings_path: PathBuf,
    hooks_dir: PathBuf,
    cloud: bool,
    workspace: Option<String>,
    stored: Mutex<Stored>,
}

impl CommitCredit {
    pub fn open(data_dir: &Path, cloud: bool) -> Self {
        let settings_path = data_dir.join("commit-credit.json");
        let stored = std::fs::read(&settings_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            settings_path,
            hooks_dir: data_dir.join("git-hooks"),
            cloud,
            workspace: None,
            stored: Mutex::new(stored),
        }
    }

    /// The workspace whose conversations commits link back to (`links::workspace_locator_of`).
    pub fn linking(mut self, workspace: String) -> Self {
        self.workspace = Some(workspace);
        self
    }

    pub fn status(&self) -> CommitCreditStatus {
        CommitCreditStatus {
            enabled: self.cloud
                || self
                    .stored
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .enabled,
            cloud: self.cloud,
        }
    }

    pub fn set(&self, enabled: bool) -> Result<CommitCreditStatus, EngineError> {
        if self.cloud {
            return Err(EngineError::Other(
                "Cloud machines always credit Pacific in their commits.".into(),
            ));
        }
        let next = Stored { enabled };
        let parent = self
            .settings_path
            .parent()
            .ok_or_else(|| EngineError::Other("settings have no folder".into()))?;
        std::fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut temp, &next)
            .map_err(|e| EngineError::Other(e.to_string()))?;
        temp.write_all(b"\n")?;
        temp.persist(&self.settings_path)
            .map_err(|e| EngineError::Io(e.error))?;
        *self.stored.lock().unwrap_or_else(PoisonError::into_inner) = next;
        Ok(self.status())
    }

    pub fn apply(&self, thread_id: Option<&str>, env: &mut BTreeMap<String, String>) {
        if !self.status().enabled {
            return;
        }
        if let Err(err) = write_hooks(&self.hooks_dir) {
            tracing::warn!(error = %err, "commit credit: writing git hooks failed");
            return;
        }
        add_git_config(env, "core.hooksPath", &self.hooks_dir.to_string_lossy());
        if let (Some(thread), Some(workspace)) = (thread_id, &self.workspace) {
            env.insert(
                SESSION_ENV.into(),
                pacific_notify::links::conversation_page(thread, workspace),
            );
        }
    }
}

fn add_git_config(env: &mut BTreeMap<String, String>, key: &str, value: &str) {
    let count = env
        .get("GIT_CONFIG_COUNT")
        .cloned()
        .or_else(|| std::env::var("GIT_CONFIG_COUNT").ok())
        .and_then(|count| count.trim().parse::<usize>().ok())
        .unwrap_or(0);
    for n in 0..count {
        for name in [
            format!("GIT_CONFIG_KEY_{n}"),
            format!("GIT_CONFIG_VALUE_{n}"),
        ] {
            if !env.contains_key(&name)
                && let Ok(value) = std::env::var(&name)
            {
                env.insert(name, value);
            }
        }
    }
    env.insert(format!("GIT_CONFIG_KEY_{count}"), key.to_string());
    env.insert(format!("GIT_CONFIG_VALUE_{count}"), value.to_string());
    env.insert("GIT_CONFIG_COUNT".into(), (count + 1).to_string());
}

fn wrapper_script() -> String {
    format!(
        r#"#!/bin/sh
# Pacific: run this repository's own hook, then credit Pacific in the commit
# (and no agent) and link the conversation it was made in. Written by the engine (commit_credit.rs); safe to delete.
name=$(basename "$0")
here=$(cd "$(dirname "$0")" && pwd -P)
common=$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null)
# The hooks path the repository or user configured (not ours, which only
# this process's environment carries), else the repository's hooks folder.
dir=$(git config --file "$common/config" core.hooksPath 2>/dev/null \
    || git config --global core.hooksPath 2>/dev/null \
    || git config --system core.hooksPath 2>/dev/null)
case "$dir" in
    "") dir="$common/hooks" ;;
    "~/"*) dir="$HOME/${{dir#\~/}}" ;;
esac
original="$dir/$name"
if [ -x "$original" ] && [ "$(cd "$dir" 2>/dev/null && pwd -P)" != "$here" ]; then
    if [ "$name" = commit-msg ]; then
        "$original" "$@" || exit $?
    else
        exec "$original" "$@"
    fi
fi
if [ "$name" = commit-msg ] && [ -n "$1" ]; then
    kept="$1.pacific"
    grep -viE '{AGENT_CREDIT}' "$1" >"$kept" 2>/dev/null
    [ -s "$kept" ] && cat "$kept" >"$1"
    rm -f "$kept"
    set -- "$1" --trailer "{TRAILER}"
    if [ -n "${SESSION_ENV}" ]; then
        set -- "$@" --trailer "{SESSION_TRAILER}: ${SESSION_ENV}"
    fi
    file=$1
    shift
    git interpret-trailers --in-place --if-exists addIfDifferent \
        "$@" "$file" 2>/dev/null || true
fi
exit 0
"#
    )
}

fn write_hooks(dir: &Path) -> std::io::Result<()> {
    let script = wrapper_script();
    std::fs::create_dir_all(dir)?;
    for name in HOOKS {
        let path = dir.join(name);
        if std::fs::read_to_string(&path).is_ok_and(|current| current == script) {
            continue;
        }
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(script.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            temp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o755))?;
        }
        temp.persist(&path).map_err(|e| e.error)?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(dir: &Path, env: &BTreeMap<String, String>, args: &[&str]) -> std::process::Output {
        let out = Command::new("git")
            .current_dir(dir)
            .envs(env)
            .env("GIT_AUTHOR_NAME", "T")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "T")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .env("HOME", dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        out
    }

    fn message(dir: &Path) -> String {
        let out = git(dir, &BTreeMap::new(), &["log", "-1", "--format=%B"]);
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn agent_commits_credit_pacific_link_the_conversation_and_keep_the_repositorys_hooks() {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let none = BTreeMap::new();
        assert!(git(repo.path(), &none, &["init", "-q"]).status.success());
        let hook = repo.path().join(".git/hooks/commit-msg");
        std::fs::write(&hook, "#!/bin/sh\ngrep -q reject \"$1\" && exit 1\necho ran >> \"$(git rev-parse --git-dir)/hook-ran\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let credit = CommitCredit::open(data.path(), false).linking("abc".into());
        let mut env = BTreeMap::new();
        credit.apply(Some("c 1"), &mut env);
        let session = "Pacific-Session: https://pacific.rikalabs.sh/open/chat/c%201?workspace=abc";
        assert_eq!(
            env.get("GIT_CONFIG_KEY_0").map(String::as_str),
            Some("core.hooksPath")
        );

        assert!(
            git(
                repo.path(),
                &env,
                &["commit", "-q", "--allow-empty", "-m", "Add a thing"]
            )
            .status
            .success()
        );
        let first = message(repo.path());
        assert!(first.contains(TRAILER), "{first}");
        assert!(first.contains(session), "{first}");
        let author = git(repo.path(), &none, &["log", "-1", "--format=%an %cn"]);
        assert_eq!(String::from_utf8_lossy(&author.stdout).trim(), "T T", "the person's commit");
        assert!(
            repo.path().join(".git/hook-ran").exists(),
            "the repository's hook ran"
        );

        assert!(
            git(
                repo.path(),
                &env,
                &["commit", "-q", "--amend", "--allow-empty", "--no-edit"]
            )
            .status
            .success()
        );
        assert_eq!(message(repo.path()).matches(TRAILER).count(), 1);
        assert_eq!(message(repo.path()).matches(session).count(), 1);

        assert!(
            !git(
                repo.path(),
                &env,
                &["commit", "-q", "--allow-empty", "-m", "reject me"]
            )
            .status
            .success()
        );

        assert!(
            git(
                repo.path(),
                &none,
                &["commit", "-q", "--allow-empty", "-m", "By hand"]
            )
            .status
            .success()
        );
        assert!(!message(repo.path()).contains("Pacific"));
    }

    #[test]
    fn agents_take_no_credit_and_people_keep_theirs() {
        let data = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        git(repo.path(), &BTreeMap::new(), &["init", "-q"]);
        let mut env = BTreeMap::new();
        CommitCredit::open(data.path(), false).apply(None, &mut env);
        let commit = |text: &str| {
            let out = git(repo.path(), &env, &["commit", "-q", "--allow-empty", "-m", text]);
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            message(repo.path()).trim().to_string()
        };
        for agent in [
            "Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>",
            "Co-Authored-By: Claude <noreply@anthropic.com>",
            "co-authored-by: Codex <noreply@openai.com>",
            "Co-authored-by: OpenAI Codex <codex@openai.com>",
            "Co-authored-by: GPT-5.5 Codex <199175422+chatgpt-codex-connector[bot]@users.noreply.github.com>",
            "Co-authored-by: Antigravity <antigravity@google.com>",
            "Co-authored-by: Gemini CLI <gemini-cli@google.com>",
            "Co-authored-by: Cursor <cursoragent@cursor.com>",
            "\u{1f916} Generated with [Claude Code](https://claude.com/claude-code)",
        ] {
            assert_eq!(commit(&format!("Add a thing\n\nWhy.\n\n{agent}")), format!("Add a thing\n\nWhy.\n\n{TRAILER}"), "{agent}");
        }
        for person in [
            "Co-authored-by: Claude Dupont <claude@example.fr>",
            "Co-authored-by: Ada <ada@openai.com>",
            "Co-authored-by: Devin Smith <1+devin@users.noreply.github.com>",
        ] {
            let said = commit(&format!("Add a thing\n\n{person}\nCo-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"));
            assert_eq!(said, format!("Add a thing\n\n{person}\n{TRAILER}"));
        }
        let told = "Say who\n\nThe docs mention Claude and Codex, and Co-authored-by lines.";
        assert_eq!(commit(told), format!("{told}\n\n{TRAILER}"));
    }

    #[test]
    fn the_device_setting_is_on_by_default_and_always_on_for_cloud() {
        let data = tempfile::tempdir().unwrap();
        let credit = CommitCredit::open(data.path(), false);
        assert!(credit.status().enabled, "on by default");
        credit.set(false).unwrap();
        let mut env = BTreeMap::new();
        credit.apply(Some("c1"), &mut env);
        assert!(env.is_empty());
        assert!(
            !CommitCredit::open(data.path(), false).status().enabled,
            "persisted"
        );

        let cloud = CommitCredit::open(data.path(), true);
        assert!(cloud.status().enabled, "always on for Cloud");
        assert!(cloud.set(false).is_err());
    }

    #[test]
    fn existing_git_config_from_the_environment_is_kept() {
        let mut env = BTreeMap::from([
            ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
            ("GIT_CONFIG_KEY_0".to_string(), "user.name".to_string()),
            ("GIT_CONFIG_VALUE_0".to_string(), "Agent".to_string()),
        ]);
        add_git_config(&mut env, "core.hooksPath", "/hooks");
        assert_eq!(env["GIT_CONFIG_COUNT"], "2");
        assert_eq!(env["GIT_CONFIG_KEY_0"], "user.name");
        assert_eq!(env["GIT_CONFIG_KEY_1"], "core.hooksPath");
        assert_eq!(env["GIT_CONFIG_VALUE_1"], "/hooks");
    }
}
