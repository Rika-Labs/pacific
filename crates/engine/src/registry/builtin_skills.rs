//! Keep provider discovery local to the run. Never install in a home directory
//! or a checkout. A provider plugin can load executable hooks, so give it a
//! fresh private directory containing only the embedded files.
use pacific_mcp::skills::{Guide, guides};
use pacific_proto::{HarnessId, RunRequest, invocation::Skill};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    sync::OnceLock,
};

#[derive(Default)]
pub(super) struct NativeSkills(OnceLock<Option<tempfile::TempDir>>);

impl NativeSkills {
    pub(super) fn prepare(
        &self,
        harness: HarnessId,
        thread: Option<&str>,
        request: &mut RunRequest,
    ) {
        // Only the engine may choose a plugin directory.
        request.env.remove(pacific_harness::PACIFIC_SKILLS_DIR);
        if thread.is_none() || !matches!(harness, HarnessId::ClaudeCode | HarnessId::Pi) {
            return;
        }
        let dir = self.0.get_or_init(|| match bundle() {
            Ok(dir) => Some(dir),
            Err(error) => {
                tracing::warn!(%error, "Pacific skills remain available via tools");
                None
            }
        });
        if let Some(path) = dir.as_ref().and_then(|dir| dir.path().to_str()) {
            request
                .env
                .insert(pacific_harness::PACIFIC_SKILLS_DIR.into(), path.into());
        }
    }
}

fn bundle() -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let dir = builder.prefix("pacific-guides-").tempdir()?;
    let manifest = dir.path().join(".claude-plugin");
    fs::create_dir(&manifest)?;
    let plugin = serde_json::json!({
        "name": "pacific-guides",
        "version": env!("CARGO_PKG_VERSION"),
        "description": "Built-in guides for working in Pacific.",
        "author": {"name": "Pacific"}
    });
    fs::write(manifest.join("plugin.json"), plugin.to_string())?;
    for guide in guides() {
        let skill = dir.path().join("skills").join(guide.native_name);
        fs::create_dir_all(&skill)?;
        fs::write(skill.join("SKILL.md"), guide.content)?;
    }
    Ok(dir)
}

// Composer references can outlive a process. Store immutable, versioned paths
// separately from the executable plugin root, including for Codex typed inputs.
fn skill_file(data: &Path, guide: Guide) -> io::Result<String> {
    let digest = Sha256::digest(guide.content.as_bytes());
    let dir = data
        .join("builtin-skills")
        .join(format!("{digest:x}"))
        .join(guide.native_name);
    fs::create_dir_all(&dir)?;
    let path = dir.join("SKILL.md");
    if !path.try_exists()? {
        let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
        temp.write_all(guide.content.as_bytes())?;
        if let Err(e) = temp.persist_noclobber(&path)
            && e.error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e.error);
        }
    }
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file()
        || metadata.len() != guide.content.len() as u64
        || fs::read(&path)? != guide.content.as_bytes()
    {
        return Err(io::Error::other("unexpected file in Pacific skill cache"));
    }
    path.to_str()
        .filter(|s| pacific_proto::invocation::valid_skill_path(s))
        .map(String::from)
        .ok_or_else(|| io::Error::other("invalid skill path"))
}

pub(crate) fn merge(data: &Path, skills: &mut Vec<Skill>) {
    for guide in guides() {
        // A user skill wins even when explicitly disabled.
        if skills
            .iter()
            .any(|s| s.name.eq_ignore_ascii_case(guide.native_name))
        {
            continue;
        }
        match skill_file(data, guide) {
            Ok(path) => skills.push(Skill {
                name: guide.native_name.to_owned(),
                path,
                description: guide.description.to_owned(),
                enabled: true,
                command: None,
            }),
            Err(error) => tracing::warn!(%error, name = guide.name, "skipping Pacific skill file"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composer_preserves_collisions_and_never_overwrites_existing_files() {
        let dir = tempfile::tempdir().unwrap();
        let mine = Skill {
            name: "pacific-drive".into(),
            path: "user/SKILL.md".into(),
            description: "mine".into(),
            enabled: false,
            command: None,
        };
        let mut skills = vec![mine.clone()];
        merge(dir.path(), &mut skills);
        assert_eq!(skills.len(), 14);
        assert_eq!(skills[0], mine);
        let file = &skills[1].path;
        assert_eq!(
            fs::read_to_string(file).unwrap(),
            guides().next().unwrap().content
        );
        fs::write(file, "preserve").unwrap();
        let mut next = vec![mine];
        merge(dir.path(), &mut next);
        assert_eq!(next.len(), 13);
        assert_eq!(fs::read_to_string(file).unwrap(), "preserve");
    }

    #[test]
    fn only_native_thread_runs_receive_a_private_bundle_including_on_resume() {
        let native = NativeSkills::default();
        let mut request: RunRequest = serde_json::from_str(
            r#"{"prompt":"p","model":null,"reasoning":null,"cwd":".","sandbox":"workspace-write","resume":"session"}"#,
        ).unwrap();
        let key = pacific_harness::PACIFIC_SKILLS_DIR;
        request.env.insert(key.into(), "/untrusted".into());
        for harness in [HarnessId::ClaudeCode, HarnessId::Pi] {
            native.prepare(harness, Some("thread"), &mut request);
            let dir = Path::new(&request.env[key]);
            assert!(dir.join(".claude-plugin/plugin.json").is_file());
            for g in guides() {
                let file = dir.join("skills").join(g.native_name).join("SKILL.md");
                assert_eq!(fs::read_to_string(file).unwrap(), g.content);
            }
        }
        native.prepare(HarnessId::Codex, Some("thread"), &mut request);
        assert!(!request.env.contains_key(key));
        native.prepare(HarnessId::ClaudeCode, None, &mut request);
        assert!(!request.env.contains_key(key));
    }
}
