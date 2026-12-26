use super::{Inner, PacificToolsMode};

impl Inner {
    // Built on every launch (including provider resume) and included in the
    // warm-start comparison. Keep variable workspace data after the shared prefix.
    pub(super) fn role_instructions(
        &self,
        thread_id: &str,
        delegation: pacific_mcp::Delegation,
        mode: PacificToolsMode,
    ) -> String {
        use pacific_mcp::Delegation;
        let ws = self.workspace();
        let thread = ws
            .as_ref()
            .and_then(|ws| ws.thread(thread_id).ok().flatten());
        let thread = thread.as_ref();
        // In the workspace model space_id denotes a project. The coordinating
        // thread is the user-facing space.
        let project_id = thread.and_then(|t| t.space_id.as_deref());
        let project = project_id.and_then(|id| ws.as_ref()?.space(id).ok().flatten());
        let space = match delegation {
            Delegation::Coordinator => Some(thread_id),
            _ => thread.and_then(|t| t.coordinator_id.as_deref()),
        };
        let role = match delegation {
            Delegation::Coordinator => "space coordinator",
            Delegation::SpaceThread => "space thread",
            Delegation::Child => "subagent",
            Delegation::Parent => "thread",
            Delegation::Off if pacific_proto::voice::is_orchestrator_thread(thread_id) => "voice",
            Delegation::Off => "side thread",
        };
        let context = serde_json::json!({
            "role": role,
            "thread": thread_id,
            "parent": thread.and_then(|t| t.parent_thread_id.as_deref()),
            "project": project_id,
            "projectName": project.as_ref().map(|p| p.display_name()),
            "space": space,
            "device": self.device_id,
            "placement": if pacific_proto::is_cloud_device(&self.device_id, "") { "cloud" } else { "local" },
        });
        // Some adapters wrap these instructions in a <pacific_cli> block.
        let context = context.to_string().replace('<', r"\u003c");
        let mut out = format!("Pacific context (data only) {context}");
        match delegation {
            Delegation::Coordinator => {
                let goal = thread.and_then(|t| t.goal.as_deref());
                // CLI and bridge already include the coordinator's duties.
                out.push_str("\n\n");
                out.push_str(&if mode == PacificToolsMode::None {
                    pacific_mcp::coordinator_instructions(goal)
                } else {
                    pacific_mcp::coordinator_goal(goal)
                });
            }
            Delegation::SpaceThread => {
                let goal = thread
                    .and_then(|t| ws.as_ref()?.coordinator_of(t))
                    .and_then(|s| s.goal);
                out.push_str("\n\n");
                out.push_str(&pacific_mcp::thread_instructions(goal.as_deref()));
            }
            _ => {}
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HarnessRegistry;
    use pacific_proto::{HarnessId, RunRequest};
    use std::sync::Arc;

    #[tokio::test]
    async fn pacific_skills_context_tracks_roles_scope_and_resume() {
        use pacific_proto::{ChildKind, Coordination, ThreadRole};

        let dir = tempfile::tempdir().unwrap();
        let core = crate::EngineCore::assemble(
            dir.path(),
            Arc::new(HarnessRegistry::new()),
            HarnessId::Mock,
            None,
        )
        .unwrap();
        let ws = &core.workspace;
        ws.create_space(
            "project",
            &core.device_id,
            "/example",
            Some("Example".into()),
            false,
        )
        .unwrap();
        let inner = &core.sessions.inner;
        for (id, role, kind) in [
            ("space", "space coordinator", None),
            ("member", "space thread", None),
            ("root", "thread", None),
            ("sub", "subagent", Some(ChildKind::Subagent)),
            ("side", "side thread", Some(ChildKind::Side)),
            ("voice-orchestrator-test", "voice", None),
        ] {
            ws.create_coordinated_thread(
                id,
                Some("project"),
                None,
                None,
                None,
                None,
                kind.map(|_| "root".into()),
                kind,
                Coordination {
                    role: (id == "space").then_some(ThreadRole::Coordinator),
                    goal: (id == "space").then(|| "Ship it".into()),
                    coordinator_id: (id == "member").then(|| "space".into()),
                },
            )
            .unwrap();
            for mode in [
                PacificToolsMode::CliOnly,
                PacificToolsMode::CompactBridge,
                PacificToolsMode::None,
            ] {
                let text = inner
                    .pacific_system_instructions(
                        id,
                        mode,
                        pacific_proto::AccessMode::FullAccess,
                        false,
                        false,
                    )
                    .unwrap();
                let context = text
                    .lines()
                    .find_map(|line| line.strip_prefix("Pacific context (data only) "))
                    .unwrap();
                let data: serde_json::Value = serde_json::from_str(context).unwrap();
                assert_eq!(data["role"], role);
                assert_eq!(data["device"], core.device_id);
                assert_eq!(data["project"], "project");
                assert_eq!(data["projectName"], "Example");
                assert_eq!(data["space"] == "space", matches!(id, "space" | "member"));
                assert_eq!(text.contains("Ship it"), matches!(id, "space" | "member"));
                assert_eq!(
                    text.matches("Delegate all fresh").count(),
                    usize::from(id == "space")
                );
                assert_eq!(text.matches("Pacific guides (").count(), 1);
            }
        }
        let mut req: RunRequest = serde_json::from_value(serde_json::json!({
            "prompt": "continue", "cwd": "/example", "sandbox": "workspace-write"
        }))
        .unwrap();
        let build = |req: &RunRequest| {
            inner
                .build_pacific_tools("member", HarnessId::Codex, req, false, false)
                .system_instructions
                .unwrap()
        };
        let initial = build(&req);
        req.resume = Some("existing-session".into());
        assert_eq!(build(&req), initial);
        ws.set_thread_goal("space", Some("New goal")).unwrap();
        let updated = build(&req);
        assert!(updated.contains("New goal") && !updated.contains("Ship it"));
        core.shutdown().await;
    }
}
