use std::path::Path;

use serde_json::Value as Json;

const BEFORE: &str = "screens%2Fchat%2F";
const NOW: &str = "screens%2Fthread%2F";
const KEYMAP: &str = "screens%2Fshell%2Fkeys.luau%3A%3Ashell_keymap.json";
const RECENT: &str = "screens%2Fshell%2Fpalette.luau%3A%3Ashell_palette_recent.json";
const DEFAULTS: [&str; 2] = ["composer.luau%3A%3Achat_new_defaults.json", "shared.luau%3A%3Achat_new_defaults.json"];
const WITH_CHIPS: [&str; 2] = ["chat_new_draft.json", "cloud_held_sends.json"];

fn chips(value: Json) -> Json {
    match value {
        Json::Object(fields) => Json::Object(
            fields
                .into_iter()
                .map(|(key, value)| match (key.as_str(), value) {
                    ("chat", value) => ("thread".to_owned(), value),
                    ("chats", value) => ("threads".to_owned(), chips(value)),
                    ("kind", Json::String(kind)) if kind == "chat" => (key, Json::from("thread")),
                    (_, value) => (key, chips(value)),
                })
                .collect(),
        ),
        Json::Array(items) => Json::Array(items.into_iter().map(chips).collect()),
        other => other,
    }
}

fn command(id: &str) -> String {
    id.replace("shell.new_chat", "shell.new_thread")
}

fn commands(value: Json) -> Json {
    match value {
        Json::Object(fields) => {
            let mut out: serde_json::Map<String, Json> = fields.iter().filter(|(id, _)| command(id) == **id).map(|(id, key)| (id.clone(), key.clone())).collect();
            for (id, key) in fields {
                out.entry(command(&id)).or_insert(key);
            }
            Json::Object(out)
        }
        Json::Array(ids) => Json::Array(ids.into_iter().map(|id| id.as_str().map(|id| Json::from(command(id))).unwrap_or(id)).collect()),
        other => other,
    }
}

fn rewrite(file: &Path, change: impl Fn(Json) -> Json) {
    let Some(held) = std::fs::read(file).ok().and_then(|bytes| serde_json::from_slice::<Json>(&bytes).ok()) else { return };
    let now = change(held.clone());
    if now != held {
        let _ = std::fs::write(file, now.to_string());
    }
}

pub fn carry(state: Option<&Path>) {
    let Some(state) = state else { return };
    let names: Vec<String> = std::fs::read_dir(state)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(BEFORE) && name.ends_with(".json"))
        .collect();
    for name in names {
        let (from, to) = (state.join(&name), state.join(name.replacen(BEFORE, NOW, 1).replace(DEFAULTS[0], DEFAULTS[1])));
        if to.exists() {
            continue;
        }
        if std::fs::rename(&from, &to).is_ok() && WITH_CHIPS.iter().any(|kept| name.ends_with(kept)) {
            rewrite(&to, chips);
        }
    }
    rewrite(&state.join(KEYMAP), commands);
    rewrite(&state.join(RECENT), commands);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn put(dir: &Path, name: &str, value: Json) {
        std::fs::write(dir.join(name), value.to_string()).unwrap();
    }

    fn held(dir: &Path, name: &str) -> Json {
        std::fs::read(dir.join(name)).map(|bytes| serde_json::from_slice(&bytes).unwrap()).unwrap_or_default()
    }

    #[test]
    fn what_was_saved_under_chats_is_read_under_threads() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path();
        put(at, "screens%2Fchat%2Fcomposer.luau%3A%3Achat_new_defaults.json", json!({ "model": "a", "project": "p" }));
        put(
            at,
            "screens%2Fchat%2Fshared.luau%3A%3Achat_new_draft.json",
            json!({ "text": "a chat", "cargo": [{ "kind": "chat", "chat": "c1", "name": "chat" }, { "kind": "image", "path": "/a.png" }] }),
        );
        put(
            at,
            "screens%2Fchat%2Fheld.luau%3A%3Acloud_held_sends.json",
            json!({ "c1": [{ "id": "h", "at": 1, "text": "hi", "req": { "chat": "c1", "text": "hi" } }] }),
        );
        put(at, KEYMAP, json!({ "shell.new_chat": "cmd+shift+o", "shell.pin": "" }));
        put(at, RECENT, json!(["menu:shell.new_chat", "session:s1"]));
        carry(Some(at));
        assert_eq!(held(at, "screens%2Fthread%2Fshared.luau%3A%3Achat_new_defaults.json"), json!({ "model": "a", "project": "p" }));
        assert_eq!(
            held(at, "screens%2Fthread%2Fshared.luau%3A%3Achat_new_draft.json"),
            json!({ "text": "a chat", "cargo": [{ "kind": "thread", "thread": "c1", "name": "chat" }, { "kind": "image", "path": "/a.png" }] })
        );
        assert_eq!(held(at, "screens%2Fthread%2Fheld.luau%3A%3Acloud_held_sends.json")["c1"][0]["req"], json!({ "thread": "c1", "text": "hi" }));
        assert_eq!(held(at, KEYMAP), json!({ "shell.new_thread": "cmd+shift+o", "shell.pin": "" }));
        assert_eq!(held(at, RECENT), json!(["menu:shell.new_thread", "session:s1"]));
        assert_eq!(std::fs::read_dir(at).unwrap().flatten().filter(|f| f.file_name().to_string_lossy().starts_with(BEFORE)).count(), 0);
    }

    #[test]
    fn what_threads_already_saved_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path();
        put(at, "screens%2Fchat%2Fwhere.luau%3A%3Achat_where.json", json!({ "device": "old" }));
        put(at, "screens%2Fthread%2Fwhere.luau%3A%3Achat_where.json", json!({ "device": "new" }));
        put(at, KEYMAP, json!({ "shell.new_chat": "cmd+1", "shell.new_thread": "cmd+2" }));
        carry(Some(at));
        assert_eq!(held(at, "screens%2Fthread%2Fwhere.luau%3A%3Achat_where.json"), json!({ "device": "new" }));
        assert_eq!(held(at, KEYMAP), json!({ "shell.new_thread": "cmd+2" }));
        carry(Some(&at.join("nowhere")));
        carry(None);
    }

    #[test]
    fn every_name_still_saved_is_one_a_file_here_saves() {
        let ui = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        for (file, name) in [
            ("screens/thread/shared.luau", "chat_new_defaults"),
            ("screens/thread/composer.luau", "chat_new_defaults_plugin"),
            ("screens/thread/shared.luau", "chat_new_draft"),
            ("screens/thread/shared.luau", "chat_places"),
            ("screens/thread/where.luau", "chat_where"),
            ("screens/thread/lanes.luau", "chat_lanes_shown"),
            ("screens/thread/held.luau", "cloud_held_sends"),
            ("screens/thread/cloud_tray.luau", "cloud_alerts_put_away"),
            ("screens/thread/appshots.luau", "appshots_enabled"),
            ("screens/shell/keys.luau", "shell_keymap"),
            ("screens/shell/palette.luau", "shell_palette_recent"),
        ] {
            let source = std::fs::read_to_string(ui.join(file)).unwrap();
            assert!(source.contains(&format!("ui.persist(\"{name}\"")), "{file} no longer saves {name}");
        }
    }
}
