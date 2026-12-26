//! The engine (also bundled on Mac) carries the guides. Tool reads never resolve
//! a path supplied by a caller or depend on the local provider's skill folders.
use crate::ToolDef;
use serde::Serialize;
use serde_json::{Value, json};

pub(crate) const LIST: &str = "list_pacific_skills";
pub(crate) const READ: &str = "read_pacific_skill";

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Guide {
    pub name: &'static str,
    pub native_name: &'static str,
    pub description: &'static str,
    #[serde(skip)]
    pub content: &'static str,
}

macro_rules! guides {
    ($($dir:literal),+ $(,)?) => {
        [$(($dir, include_str!(concat!("../skills/", $dir, "/SKILL.md")))),+]
    };
}

pub fn guides() -> impl Iterator<Item = Guide> {
    guides![
        "pacific",
        "pacific-projects",
        "pacific-spaces",
        "pacific-threads",
        "pacific-drive",
        "pacific-plans",
        "pacific-automations",
        "pacific-cloud",
        "pacific-devices",
        "pacific-files",
        "pacific-tools",
        "pacific-integrations",
        "pacific-visuals",
        "pacific-customization",
    ]
    .into_iter()
    .map(|(native_name, content)| Guide {
        name: native_name.strip_prefix("pacific-").unwrap_or(native_name),
        native_name,
        description: content
            .lines()
            .nth(2)
            .and_then(|s| s.strip_prefix("description: "))
            .unwrap_or_default(),
        content,
    })
}

pub fn topics() -> String {
    guides().map(|g| g.name).collect::<Vec<_>>().join(", ")
}

pub(crate) fn index() -> String {
    let names = topics();
    format!(
        "Pacific guides ({names}). Use `list_pacific_skills` for summaries or `read_pacific_skill` with {{\"name\":\"drive\"}} for a topic."
    )
}

pub(crate) fn catalog() -> [ToolDef; 2] {
    [
        ToolDef {
            name: LIST,
            description: "List the built-in Pacific skills and when to use them.",
            input_schema: json!({"type":"object","properties":{}}),
        },
        ToolDef {
            name: READ,
            description: "Read a built-in Pacific skill by name.",
            input_schema: json!({
                "type": "object",
                "properties": {"name":{"type":"string","description":"A topic or native skill name from list_pacific_skills."}},
                "required": ["name"],
                "examples": [{"name":"projects"}]
            }),
        },
    ]
}

pub(crate) fn list() -> Value {
    json!({"skills": guides().collect::<Vec<_>>()})
}

pub(crate) fn read(args: Value) -> anyhow::Result<Value> {
    let name = args["name"].as_str().unwrap_or_default();
    let Some(guide) = guides().find(|g| name == g.name || name == g.native_name) else {
        anyhow::bail!("Unknown Pacific skill. Choose a name from list_pacific_skills.");
    };
    let mut result = json!(guide);
    result["content"] = json!(guide.content);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_role_can_discover_and_read_the_same_guides_without_engine_rpc() {
        use crate::{Delegation::*, Origin, Pacific, Tools};
        for delegation in [Off, Parent, Child, Coordinator, SpaceThread] {
            let origin = Origin {
                delegation,
                thread_id: Some("local".into()),
                ..Origin::default()
            };
            let tools = Tools::new(std::sync::Arc::new(Pacific::new(0, None, origin)));
            let result = tools
                .call("pacific_call", json!({"tool": LIST}))
                .await
                .unwrap();
            assert_eq!(result, list());
            let def = tools.list().into_iter().find(|t| t.name == READ).unwrap();
            assert_eq!(def.input_schema["required"], json!(["name"]));
            let drive = tools.call(READ, json!({"name": "drive"})).await.unwrap();
            assert!(
                drive["content"]
                    .as_str()
                    .unwrap()
                    .contains("Projects/{project}/spaces/{space}/threads/")
            );
            for invalid in [json!({}), json!({"name":"../etc"}), json!({"name":2})] {
                assert!(tools.call(READ, invalid).await.is_err());
            }
        }
    }

    #[test]
    fn guides_cover_private_drive_and_active_automation_workflows() {
        for (name, expected) in [
            (
                "drive",
                &[
                    "private",
                    "Projects/{project}/spaces/{space}/",
                    "Projects/{project}/threads/",
                    "Threads/",
                    "save_artifact",
                    "read_artifact",
                    "list_drive_files",
                    "read_drive_file",
                    "write_drive_file",
                    "search_drive",
                    "move_drive_file",
                    "delete_drive_file",
                    "create_drive_folder",
                ][..],
            ),
            (
                "automations",
                &[
                    "autonomously",
                    "activate",
                    "schedule",
                    "manual",
                    "webhook",
                    "create_automation",
                    "list_automations",
                    "get_automation",
                    "update_automation",
                    "run_automation",
                    "pause_automation",
                    "resume_automation",
                    "delete_automation",
                    "list_automation_runs",
                    "cancel_automation_run",
                    "rotate_automation_webhook",
                ][..],
            ),
        ] {
            let guide = guides().find(|g| g.name == name).unwrap();
            for term in expected {
                assert!(guide.content.contains(*term), "{name}: {term}");
            }
        }
    }

    #[test]
    fn one_portable_skill_per_topic() {
        let mut names = std::collections::HashSet::new();
        let index = index();
        for guide in guides() {
            assert!(names.insert(guide.name));
            assert!(!guide.description.is_empty());
            assert!(guide.content.starts_with(&format!(
                "---\nname: {}\ndescription: {}\n---\n\n# ",
                guide.native_name, guide.description
            )));
            assert_eq!(
                read(json!({"name": guide.native_name})).unwrap()["content"],
                guide.content
            );
            assert!(index.contains(guide.name));
            assert!(!index.contains(guide.description));
        }
        assert_eq!(names.len(), 14);
        assert!(read(json!({"name": "../../SKILL.md"})).is_err());
    }
}
