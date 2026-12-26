use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Duration, Utc};
use pacific_proto::{Thread, ThreadArtifact};
use serde::{Deserialize, Serialize};

use crate::EngineError;
use crate::repos::Repos;
use crate::source_control::{BranchPullRequest, GitHubCli};
use crate::workspace_host::WorkspaceHost;

mod mirror;

const CONVERSATION: &str = "/open/chat/";
const MERGED_BEFORE_ROW: Duration = Duration::minutes(5);

#[derive(Clone)]
pub(crate) struct Artifacts {
    root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactText {
    #[serde(flatten)]
    pub artifact: ThreadArtifact,
    #[serde(rename = "chatId")]
    pub thread_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive: Option<serde_json::Value>,
}

fn invalid(message: &str) -> EngineError {
    EngineError::Other(message.to_owned())
}

fn one_file_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl Artifacts {
    pub(crate) fn new(uploads: &Path) -> Self {
        Self { root: uploads.join("artifacts") }
    }

    fn file(&self, thread: &str, id: &str) -> Result<PathBuf, EngineError> {
        if !one_file_name(thread) || !one_file_name(id) {
            return Err(invalid("that isn't an artifact's id"));
        }
        let folder = self.root.join(thread);
        if self.root.is_symlink() || folder.is_symlink() {
            return Err(invalid("invalid artifact folder"));
        }
        Ok(folder.join(format!("{id}.md")))
    }

    pub(crate) fn save(
        &self,
        workspace: &WorkspaceHost,
        thread_id: &str,
        id: Option<&str>,
        title: &str,
        text: &str,
    ) -> Result<ThreadArtifact, EngineError> {
        self.save_revision(workspace, thread_id, id, title, text, None)
    }

    pub(crate) fn save_revision(
        &self,
        workspace: &WorkspaceHost,
        thread_id: &str,
        id: Option<&str>,
        title: &str,
        text: &str,
        rev: Option<serde_json::Value>,
    ) -> Result<ThreadArtifact, EngineError> {
        let _local = workspace.drive().lock_local();
        let title: String = pacific_proto::view::single_line(title)
            .trim()
            .chars()
            .take(pacific_proto::THREAD_ARTIFACT_MAX_TITLE_CHARS)
            .collect();
        if title.is_empty() {
            return Err(invalid("an artifact needs a title"));
        }
        if text.trim().is_empty() || text.len() > pacific_proto::THREAD_ARTIFACT_MAX_BYTES {
            return Err(EngineError::Other(format!(
                "an artifact holds 1 byte to {} KB of Markdown",
                pacific_proto::THREAD_ARTIFACT_MAX_BYTES / 1024
            )));
        }
        let thread = workspace.thread(thread_id)?.ok_or_else(|| invalid("no such thread"))?;
        let id = match id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) if thread.artifacts.iter().any(|a| a.id == id) => id.to_owned(),
            Some(id) => {
                return Err(EngineError::Other(format!(
                    "this thread has no artifact {id:?}: leave the id out to save a new one"
                )));
            }
            None => crate::new_id().chars().take(8).collect(),
        };
        let path = self.file(thread_id, &id)?;
        let artifact = ThreadArtifact { id, title, at: Utc::now() };
        self.store(workspace, &thread, &artifact, &path, text, rev)?;
        workspace.put_thread_artifact(thread_id, &artifact)?;
        workspace.drive().wake.notify_one();
        Ok(artifact)
    }

    pub(crate) fn read(
        &self,
        workspace: &WorkspaceHost,
        thread_id: &str,
        id: &str,
    ) -> Result<ArtifactText, EngineError> {
        let artifact = workspace
            .thread(thread_id)?
            .and_then(|thread| thread.artifacts.into_iter().find(|a| a.id == id))
            .ok_or_else(|| invalid("that artifact is gone"))?;
        let text = std::fs::read_to_string(self.file(thread_id, id)?).map_err(|error| {
            tracing::warn!(thread = %thread_id, %error, "an artifact's file couldn't be read");
            invalid("that artifact's file couldn't be read")
        })?;
        Ok(ArtifactText { artifact, thread_id: thread_id.to_owned(), text, drive: None })
    }

    pub(crate) fn forget(&self, thread_id: &str) {
        if one_file_name(thread_id) {
            let _ = std::fs::remove_dir_all(self.root.join(thread_id));
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadOutcome {
    #[serde(rename = "chatId")]
    pub thread_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shipped_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<BranchPullRequest>,
}

pub(crate) async fn thread_outcomes(
    repos: &Repos,
    github: &GitHubCli,
    project: &Path,
    threads: &[Thread],
    refresh: bool,
) -> Vec<ThreadOutcome> {
    let Some(first) = threads.iter().map(|t| t.created_at).min() else {
        return Vec::new();
    };
    let landed = async {
        match repos.landed_since(project, first).await {
            Ok(commits) => commits,
            Err(error) => {
                tracing::debug!(%error, "what landed on the default branch couldn't be read");
                Vec::new()
            }
        }
    };
    let pull_requests = async {
        if threads.iter().all(|t| t.branch.is_none()) {
            return Vec::new();
        }
        let Some(repository) = repos.github_repo(project).await else {
            return Vec::new();
        };
        github.branch_pull_requests(&repository, refresh).await.unwrap_or_else(|error| {
            tracing::debug!(%error, "a space's pull requests couldn't be read");
            Vec::new()
        })
    };
    let (landed, pull_requests) = tokio::join!(landed, pull_requests);
    outcomes(threads, &landed, &pull_requests)
}

fn outcomes(
    threads: &[Thread],
    landed: &[(DateTime<Utc>, String)],
    pull_requests: &[BranchPullRequest],
) -> Vec<ThreadOutcome> {
    let mut landed_at: HashMap<&str, DateTime<Utc>> = HashMap::new();
    for (at, message) in landed {
        for thread in conversations(message) {
            landed_at.entry(thread).and_modify(|first| *first = (*first).min(*at)).or_insert(*at);
        }
    }
    threads
        .iter()
        .filter_map(|thread| {
            let pull_request = pull_requests
                .iter()
                .filter(|pr| {
                    thread.branch.as_deref() == Some(pr.branch.as_str())
                        && pr.created_at >= thread.created_at - MERGED_BEFORE_ROW
                })
                .max_by_key(|pr| pr.created_at)
                .cloned();
            let merged_at = pull_request.as_ref().and_then(|pr| pr.merged_at);
            let shipped_at = [landed_at.get(thread.id.as_str()).copied(), merged_at]
                .into_iter()
                .flatten()
                .min();
            (shipped_at.is_some() || pull_request.is_some()).then(|| ThreadOutcome {
                thread_id: thread.id.clone(),
                shipped_at,
                pull_request,
            })
        })
        .collect()
}

fn conversations(message: &str) -> impl Iterator<Item = &str> {
    message.split(CONVERSATION).skip(1).map(|rest| {
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
            .unwrap_or(rest.len());
        &rest[..end]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::HarnessRegistry;
    use pacific_proto::{ChangeRequestState, ThreadRole, Coordination, HarnessId};
    use std::process::Command;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(secs, 0).unwrap()
    }

    fn core() -> (tempfile::TempDir, crate::EngineCore) {
        let temp = tempfile::tempdir().unwrap();
        let core = crate::EngineCore::assemble_with_profile(
            crate::EngineProfile::local(temp.path()).unwrap(),
            std::sync::Arc::new(HarnessRegistry::new()),
            HarnessId::Codex,
            None,
        )
        .unwrap();
        (temp, core)
    }

    fn make(core: &crate::EngineCore, id: &str, coordination: Coordination) -> Thread {
        core.workspace
            .create_coordinated_thread(id, None, Some(&core.device_id), None, None, None, None, None, coordination)
            .unwrap();
        core.workspace.thread(id).unwrap().unwrap()
    }

    #[tokio::test]
    async fn an_artifact_is_saved_changed_and_read_by_its_thread() {
        let (dir, core) = core();
        let space = make(&core, "space", Coordination {
            role: Some(ThreadRole::Coordinator),
            goal: Some("  Ship it  ".into()),
            coordinator_id: None,
        });
        assert_eq!(space.goal.as_deref(), Some("Ship it"));
        let kept = Artifacts::new(dir.path());
        let plan = kept.save(&core.workspace, "space", None, "The\nplan", "# Plan").unwrap();
        assert_eq!(plan.title, "The plan");
        let again = kept.save(&core.workspace, "space", Some(&plan.id), "The plan, again", "# Two").unwrap();
        assert_eq!(again.id, plan.id);
        let read = kept.read(&core.workspace, "space", &plan.id).unwrap();
        assert_eq!((read.text.as_str(), read.artifact.title.as_str()), ("# Two", "The plan, again"));
        assert_eq!(core.workspace.thread("space").unwrap().unwrap().artifacts.len(), 1);

        assert!(kept.save(&core.workspace, "space", Some("../x"), "x", "x").is_err());
        assert!(kept.save(&core.workspace, "space", None, " ", "x").is_err());
        assert!(kept.save(&core.workspace, "space", None, "x", " ").is_err());
        let huge = "x".repeat(pacific_proto::THREAD_ARTIFACT_MAX_BYTES + 1);
        assert!(kept.save(&core.workspace, "space", None, "x", &huge).is_err());
        assert!(kept.save(&core.workspace, "nobody", None, "x", "x").is_err());
        assert!(kept.read(&core.workspace, "space", "gone").is_err());
        kept.forget("space");
        assert!(kept.read(&core.workspace, "space", &plan.id).is_err());
        core.sessions.shutdown().await;
    }

    #[test]
    fn a_commit_names_every_conversation_it_came_from() {
        let message = "Squash (#4)\n\n* one\n\nPacific-Session: https://x.y/open/chat/aa-1?workspace=w\n\n\
                       * two\nPacific-Session: https://x.y/open/chat/bb_2\n";
        assert_eq!(conversations(message).collect::<Vec<_>>(), ["aa-1", "bb_2"]);
        assert_eq!(conversations("nothing").count(), 0);
    }

    #[tokio::test]
    async fn a_thread_shipped_when_its_work_reached_the_default_branch() {
        let (_dir, core) = core();
        let of = |branch: &str| {
            let mut thread = make(&core, branch, Coordination::default());
            thread.branch = Some(format!("pacific/{branch}"));
            thread.created_at = at(1_000);
            thread
        };
        let threads = [of("landed"), of("merged"), of("open"), of("idle")];
        let pr = |branch: &str, number: u64, created: i64, merged: Option<i64>| BranchPullRequest {
            number,
            url: format!("https://github.com/a/b/pull/{number}"),
            title: branch.into(),
            state: if merged.is_some() { ChangeRequestState::Merged } else { ChangeRequestState::Open },
            branch: format!("pacific/{branch}"),
            created_at: at(created),
            merged_at: merged.map(at),
        };
        let commits = [
            (at(3_000), "x /open/chat/landed?workspace=w".to_owned()),
            (at(2_000), "y /open/chat/landed?workspace=w".to_owned()),
            (at(2_500), "someone else's".to_owned()),
        ];
        let requests = [pr("merged", 1, 10, Some(20)), pr("merged", 2, 1_500, Some(1_800)), pr("open", 3, 1_500, None)];
        let found = outcomes(&threads, &commits, &requests);
        let by = |id: &str| found.iter().find(|o| o.thread_id == id);
        assert_eq!(by("landed").unwrap().shipped_at, Some(at(2_000)));
        assert_eq!(by("merged").unwrap().shipped_at, Some(at(1_800)));
        assert_eq!(by("merged").unwrap().pull_request.as_ref().unwrap().number, 2);
        assert_eq!(by("open").unwrap().shipped_at, None);
        assert_eq!(by("open").unwrap().pull_request.as_ref().unwrap().number, 3);
        assert!(by("idle").is_none());
        core.sessions.shutdown().await;
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[tokio::test]
    async fn only_the_default_branch_counts_as_landed() {
        let (dir, core) = core();
        let remote = dir.path().join("remote");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&remote).unwrap();
        git(&remote, &["init", "-q", "-b", "trunk"]);
        git(&remote, &["commit", "-q", "--allow-empty", "-m", "start"]);
        git(dir.path(), &["clone", "-q", &remote.to_string_lossy(), &repo.to_string_lossy()]);
        let said = |id: &str| format!("Work\n\nPacific-Session: https://x.y/open/chat/{id}?workspace=w");
        git(&repo, &["commit", "-q", "--allow-empty", "-m", &said("local")]);
        git(&repo, &["checkout", "-q", "-b", "side"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", &said("unmerged")]);
        git(&remote, &["commit", "-q", "--allow-empty", "-m", &said("pushed")]);
        git(&repo, &["fetch", "-q"]);

        let landed = core.repos.landed_since(&repo, Utc::now() - Duration::hours(1)).await.unwrap();
        let mut found: Vec<&str> = landed.iter().flat_map(|(_, message)| conversations(message)).collect();
        found.sort_unstable();
        assert_eq!(found, ["local", "pushed"]);

        git(&repo, &["remote", "remove", "origin"]);
        git(&repo, &["branch", "-q", "-m", "trunk", "main"]);
        let landed = core.repos.landed_since(&repo, Utc::now() - Duration::hours(1)).await.unwrap();
        assert_eq!(landed.iter().flat_map(|(_, m)| conversations(m)).collect::<Vec<_>>(), ["local"]);
        assert!(core.repos.landed_since(dir.path(), Utc::now()).await.is_err());
        core.sessions.shutdown().await;
    }
}
