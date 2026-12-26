use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use serde_json::json;
use pacific_theme::CustomThemeLibrary;
pub use pacific_theme::catalog::{Choice, TemplateTheme, chosen, choice_of, find_builtin, save_choice};
use pacific_theme::catalog::{self, describe};
use zgx_desktop::WindowContext;
use zgx_script::{ScriptHost, Shared, Value};

use crate::auth::text;
use crate::plugins::json_value;

async fn off_thread<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (tell, mut heard) = zgx::task::latest::<T>();
    std::thread::spawn(move || {
        tell.send(work());
    });
    heard.recv().await
}

fn data_dir() -> Option<PathBuf> {
    crate::engine::data_dir()
}

thread_local! {
    static LIBRARY: RefCell<Option<Rc<Shared>>> = const { RefCell::new(None) };
    static TEMPLATES: RefCell<Vec<TemplateTheme>> = const { RefCell::new(Vec::new()) };
    static WATCH: RefCell<Option<crate::engine::rpc::Watch>> = const { RefCell::new(None) };
}

fn publish() {
    let Some(shared) = LIBRARY.with(|l| l.borrow().clone()) else { return };
    let Some(dir) = data_dir() else { return };
    let (library, warning) = match CustomThemeLibrary::load(&dir) {
        Ok(library) => (library, None),
        Err(error) => (CustomThemeLibrary::default(), Some(error.to_string())),
    };
    let described = TEMPLATES.with(|t| describe(&library, &t.borrow(), &chosen(&dir), warning.as_deref()));
    shared.set(json_value(&described));
}

pub fn set_templates(themes: Vec<TemplateTheme>) {
    let changed = TEMPLATES.with(|t| {
        let mut t = t.borrow_mut();
        let changed = *t != themes;
        *t = themes;
        changed
    });
    if changed {
        publish();
    }
}

fn said(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub fn install(_cx: &mut WindowContext, host: &ScriptHost) {
    let shared = Rc::new(host.shared("themes.library", Value::record([("state", Value::from("loading"))])));
    LIBRARY.with(|l| *l.borrow_mut() = Some(shared));
    publish();
    crate::engine::get().on_connect(|rpc| {
        let watch = rpc.watch("WatchThemes", json!({}), |_| publish());
        WATCH.with(|w| *w.borrow_mut() = Some(watch));
        publish();
    });
    host.async_action("themes.import", move |arg| async move {
        let dir = data_dir().ok_or("Themes aren't available right now")?;
        let path = PathBuf::from(text(&arg));
        if path.as_os_str().is_empty() {
            return Err("Choose a theme file or an extension's folder.".into());
        }
        let imported = off_thread(move || catalog::import(&dir, &path).map_err(said)).await.ok_or("The import stopped")??;
        publish();
        Ok(json_value(&json!({ "entry": imported.entry, "variants": imported.variants, "skipped": imported.skipped })))
    });
    host.action("themes.remove", move |arg| {
        let Some(dir) = data_dir() else { return };
        if let Err(error) = catalog::remove(&dir, &text(&arg)) {
            eprintln!("pacific-zgx: themes: {error}");
        }
        publish();
    });
    host.async_action("themes.rename", move |arg| async move {
        let dir = data_dir().ok_or("Themes aren't available right now")?;
        let id = arg.field("id").map(text).unwrap_or_default();
        let name = arg.field("name").map(text).unwrap_or_default();
        catalog::rename(&dir, &id, &name).map_err(said)?;
        publish();
        Ok(Value::Nil)
    });
    host.async_action("themes.choose", move |arg| async move {
        let dir = data_dir().ok_or("Themes aren't available right now")?;
        catalog::choose(&dir, &crate::plugins::value_json(&arg)).map_err(said)?;
        publish();
        Ok(Value::Nil)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use serde_json::Value as Json;
    use pacific_theme::ThemeVariant;
    use pacific_theme::catalog::{Builtin, Palette, builtin, import, legibility, remove, rename};

    fn palette(v: &ThemeVariant, entry: &str) -> Json {
        let kind = if v.appearance.is_dark() { "dark" } else { "light" };
        Palette::of(v).to_json(Some((&v.id, &v.name, kind, entry)))
    }

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("ui/tests/fixtures/themes").join(name)
    }

    fn data(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zgx-themes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn library(dir: &Path) -> CustomThemeLibrary {
        CustomThemeLibrary::load(dir).unwrap()
    }

    #[test]
    fn a_vs_code_theme_with_comments_imports_as_a_palette() {
        let dir = data("import");
        let imported = import(&dir, &fixture("Harbor Night.json")).unwrap();
        assert_eq!(imported.variants.len(), 1, "{imported:?}");
        let described = describe(&library(&dir), &[], &Choice::default(), None);
        let p = described["list"].as_array().unwrap().iter().find(|p| p["entry"] == imported.entry).unwrap();
        assert_eq!(p["kind"], "dark", "type: dark");
        assert_eq!(p["name"], "Harbor Night");
        assert_eq!(p["background"], "#14181f");
        assert_eq!(p["text"], "#d8dee9");
        assert_eq!(p["syntax"].as_array().unwrap().len(), 12);
        assert_eq!(p["syntax"][0], "#5c6773", "comments, from tokenColors");
        assert_eq!(p["syntax"][1], "#c792ea", "keywords");
        let entry = described["entries"].as_array().unwrap().last().unwrap();
        assert_eq!((entry["name"].as_str(), entry["source"].as_str()), (Some("Harbor Night"), Some("imported")));
    }

    #[test]
    fn a_light_theme_is_told_light() {
        let dir = data("light");
        let imported = import(&dir, &fixture("Paper Mill.json")).unwrap();
        let described = describe(&library(&dir), &[], &Choice::default(), None);
        let p = described["list"].as_array().unwrap().iter().find(|p| p["entry"] == imported.entry).unwrap();
        assert_eq!(p["kind"], "light");
    }

    #[test]
    fn an_extension_folder_imports_too() {
        let dir = data("folder");
        let ext = dir.join("harbor-ext");
        std::fs::create_dir_all(ext.join("themes")).unwrap();
        std::fs::copy(fixture("Harbor Night.json"), ext.join("themes/harbor.json")).unwrap();
        std::fs::write(
            ext.join("package.json"),
            r#"{ "name": "harbor-ext", "contributes": { "themes": [{ "label": "Harbor Night", "uiTheme": "vs-dark", "path": "./themes/harbor.json" }] } }"#,
        )
        .unwrap();
        let imported = import(&dir, &ext).unwrap();
        assert_eq!(imported.variants.len(), 1, "{imported:?}");
        assert_eq!(library(&dir).entry(&imported.entry).unwrap().name, "harbor-ext");
    }

    #[test]
    fn imports_rename_and_remove_and_are_kept() {
        let dir = data("keep");
        let first = import(&dir, &fixture("Harbor Night.json")).unwrap();
        let again = import(&dir, &fixture("Harbor Night.json")).unwrap();
        assert_ne!(first.entry, again.entry, "a second import is a second entry");
        rename(&dir, &first.entry, "Harbor").unwrap();
        assert_eq!(library(&dir).entry(&first.entry).unwrap().name, "Harbor");
        let described = describe(&library(&dir), &[], &Choice::default(), None);
        assert!(described["list"].as_array().unwrap().iter().any(|p| p["entry"] == first.entry && p["name"] == "Harbor"));
        assert!(rename(&dir, &first.entry, "  ").is_err());
        assert!(remove(&dir, &first.entry).unwrap());
        assert!(!remove(&dir, &first.entry).unwrap());
        assert_eq!(library(&dir).entries.len(), 1);
    }

    #[test]
    fn a_broken_file_says_what_s_wrong_and_changes_nothing() {
        let dir = data("broken");
        let error = import(&dir, &fixture("Broken.json")).unwrap_err().to_string();
        assert!(error.starts_with("could not parse JSONC theme"), "{error}");
        let missing = import(&dir, &fixture("nowhere.json")).unwrap_err().to_string();
        assert!(missing.starts_with("could not resolve"), "{missing}");
        assert!(library(&dir).entries.is_empty());
    }

    use pacific_theme::Color;
    use zgx_script::testing::TestApp;

    const ROLES: &[&str] = &[
        "pacific.window", "background", "glass.tint", "popover.bg", "surface.sunken", "surface.base", "surface.raised", "surface.overlay",
        "text.primary", "text.secondary", "text.tertiary", "text.disabled", "border", "border.subtle", "border.strong", "pacific.edge",
        "hover", "pressed", "selection", "selection.item", "focus.ring", "accent", "accent.hover", "accent.text", "pacific.accents.default",
        "danger", "warning", "success", "info", "pacific.selected.flat.bg", "pacific.selected.bg", "pacific.menu.tint", "pacific.menu.solid",
        "pacific.composer.tint", "pacific.composer.solid", "pacific.composer.edge", "pacific.island.tint", "pacific.panel.tint", "pacific.field.glass",
        "pacific.field.glass_hover",
        "pacific.sidebar.tint", "pacific.tab.selected", "pacific.tab.hover", "pacific.settings.tint", "pacific.settings.note", "pacific.settings.comment",
        "pacific.bar.ink", "pacific.bar.hover", "pacific.bar.pressed", "caption.pressed", "pacific.primary.bg", "pacific.primary.text",
        "pacific.destructive.bg", "pacific.destructive.text", "pacific.diff.added", "pacific.diff.removed", "pacific.git.modified",
        "pacific.git.added", "pacific.git.deleted", "pacific.pr.open", "pacific.pr.merged", "pacific.status.approval", "pacific.status.dot.done",
        "pacific.status.failed", "pacific.tone.accent.ink", "pacific.tone.danger.ink", "pacific.tone.success.ink", "pacific.tone.warning.ink",
        "pacific.tone.info.ink", "pacific.visual.series.teal",
    ];
    const SYNTAX_ROLES: &[&str] = &[
        "text", "keyword", "string", "escape", "regex", "number", "constant", "comment", "function", "macro", "type", "variable",
        "property", "attribute", "label", "operator", "punctuation", "tag", "heading", "link", "url", "emphasis", "strong", "quote",
        "inserted", "deleted", "hunk", "meta",
    ];
    const QUIET: &[&str] = &["comment", "url", "punctuation"];

    fn ui() -> PathBuf {
        std::env::var_os("PACIFIC_ZGX_TEST_UI").map(PathBuf::from).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("ui"))
    }

    struct Rig {
        app: TestApp,
    }

    impl Rig {
        fn new() -> Self {
            let entry = ui().join("theme_check_fixture.luau");
            let app = TestApp::new(|runtime| ScriptHost::new(runtime, entry));
            app.frames(4);
            let keys: Vec<Json> = ROLES.iter().map(|k| json!(k)).chain(SYNTAX_ROLES.iter().map(|k| json!(format!("pacific.syntax.{k}")))).collect();
            app.host.shared("theme_check.keys", Value::Nil).set(json_value(&Json::Array(keys)));
            Rig { app }
        }

        fn run(&self, command: &str) -> Json {
            assert!(self.app.host.run_command(command), "no command {command}");
            self.app.frames(3);
            assert!(self.app.host.run_command("read"));
            self.app.frames(2);
            crate::plugins::value_json(&self.app.host.shared("theme_check.report", Value::Nil).signal().with_untracked(Value::clone))
        }

        fn wear(&self, slots: &Json, kind: &str) -> Json {
            self.app.host.shared("theme_check.slots", Value::Nil).set(json_value(slots));
            self.app.host.shared("theme_check.kind", Value::Nil).set(Value::from(kind));
            self.run("wear")
        }
    }

    fn color(value: &Json) -> Color {
        let text = value.as_str().unwrap_or_else(|| panic!("not a colour: {value}"));
        text.parse().unwrap_or_else(|_| panic!("not a colour: {text}"))
    }

    fn same(a: &str, b: &str) -> bool {
        let norm = |s: &str| {
            let s = s.to_ascii_lowercase();
            if s.len() == 9 && s.ends_with("ff") { s[..7].to_string() } else { s }
        };
        norm(a) == norm(b)
    }

    fn slots_of(theme: &Builtin) -> Json {
        let mut out = json!({});
        for v in &theme.variants {
            out[if v.appearance.is_dark() { "dark" } else { "light" }] = palette(v, &theme.id);
        }
        out
    }

    #[test]
    fn every_theme_sets_every_role_and_reads() {
        let rig = Rig::new();
        let mut worn = 0;
        let mut fixes = Vec::new();
        let mut failures = Vec::new();
        for theme in builtin().into_iter().filter(|b| b.id != "pacific") {
            let slots = slots_of(&theme);
            for v in &theme.variants {
                let kind = if v.appearance.is_dark() { "dark" } else { "light" };
                let report = rig.wear(&slots, kind);
                let what = format!("{} ({kind})", v.name);
                assert_eq!(report["current"], format!("theme-{kind}"), "{what}: {report}");
                worn += 1;
                let resolved = &report["resolved"];
                let written = report["written"].as_object().unwrap_or_else(|| panic!("{what}: nothing written: {report}"));
                for role in ROLES.iter().map(|r| r.to_string()).chain(SYNTAX_ROLES.iter().map(|s| format!("pacific.syntax.{s}"))) {
                    if !written.contains_key(&role) {
                        failures.push(format!("{what}: {role} isn't set"));
                    }
                }
                for (role, value) in written {
                    // The renderer expands a shadow expression into a list of layers.
                    if role == "pacific.menu.popover_shadow" {
                        let layer = &resolved[role][0];
                        assert_eq!(layer["blur"].as_f64(), Some(14.0), "{what}: {role}");
                        assert_eq!(color(&layer["color"]).a, if kind == "dark" { 0x52 } else { 0x1c });
                        continue;
                    }
                    let got = resolved[role].as_str().unwrap_or("");
                    if got.is_empty() {
                        failures.push(format!("{what}: {role} doesn't resolve"));
                    } else if let Some(hex) = value.as_str().filter(|s| s.starts_with('#'))
                        && !same(hex, got)
                    {
                        failures.push(format!("{what}: {role} wrote {hex}, resolves {got}"));
                    }
                }
                let accent = color(&resolved["accent"]);
                let ring = color(&resolved["focus.ring"]);
                if (ring.r, ring.g, ring.b) != (accent.r, accent.g, accent.b) {
                    failures.push(format!("{what}: the focus ring isn't the accent's"));
                }
                let window = color(&resolved["pacific.window"]);
                let menu = color(&resolved["pacific.menu.solid"]);
                let mut check = |role: &str, on: Color, min: f32| {
                    let c = color(&resolved[role]).contrast(on);
                    if c < min - 0.01 {
                        failures.push(format!("{what}: {role} reads {c:.2}:1 (wants {min})"));
                    }
                };
                for under in [window, menu] {
                    check("text.primary", under, 4.5);
                    check("text.secondary", under, 4.5);
                    check("text.tertiary", under, 3.0);
                }
                check("accent", window, 3.0);
                for role in [
                    "pacific.diff.added", "pacific.diff.removed", "pacific.git.modified", "pacific.git.added", "pacific.git.deleted",
                    "pacific.pr.open", "pacific.pr.merged", "pacific.status.approval", "pacific.status.failed", "pacific.status.dot.done",
                    "pacific.tone.accent.ink", "pacific.tone.danger.ink", "pacific.tone.success.ink", "pacific.tone.warning.ink", "pacific.tone.info.ink",
                ] {
                    check(role, window, 4.5);
                }
                for s in SYNTAX_ROLES {
                    check(&format!("pacific.syntax.{s}"), window, if QUIET.contains(s) { 3.0 } else { 4.5 });
                }
                check("pacific.primary.text", color(&resolved["pacific.primary.bg"]), 4.5);
                check("accent.text", accent, 3.0);
                check("pacific.destructive.text", color(&resolved["pacific.destructive.bg"]), 3.0);
                for under in [window, menu] {
                    check("terminal.foreground", under, 4.5);
                    for n in 0..16 {
                        let dim = if kind == "dark" { n == 0 || n == 8 } else { n == 7 || n == 15 };
                        check(&format!("terminal.ansi.{n}"), under, if dim { 3.0 } else { 4.5 });
                    }
                }
                let said: std::collections::BTreeSet<String> = legibility(&Palette::of(v), kind).iter().map(|f| format!("{} {} → {}", f.role, f.from, f.to)).collect();
                let moved: std::collections::BTreeSet<String> = report["fixes"].as_array().into_iter().flatten().map(|f| format!("{} {} → {}", f["role"].as_str().unwrap_or(""), f["from"].as_str().unwrap_or(""), f["to"].as_str().unwrap_or(""))).collect();
                if said != moved {
                    failures.push(format!("{what}: the window moved {moved:?}, catalog::legibility says {said:?}"));
                }
                for fix in report["fixes"].as_array().into_iter().flatten() {
                    fixes.push(format!("{what}: {} {} → {} (to {}:1)", fix["role"].as_str().unwrap_or(""), fix["from"].as_str().unwrap_or(""), fix["to"].as_str().unwrap_or(""), fix["min"]));
                }
            }
        }
        let variants: usize = builtin().iter().filter(|b| b.id != "pacific").map(|b| b.variants.len()).sum();
        assert_eq!(worn, variants);
        eprintln!("{} inks moved to stay legible:\n{}", fixes.len(), fixes.join("\n"));
        if let Some(path) = std::env::var_os("ZGX_THEME_FIXES") {
            let _ = std::fs::write(path, fixes.join("\n"));
        }
        assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
    }

    #[test]
    fn each_scheme_wears_its_own_slot_and_an_empty_one_is_pacific_s() {
        let rig = Rig::new();
        let pacific = rig.wear(&json!({}), "dark");
        assert_eq!(pacific["names"], json!({ "dark": "theme-dark", "light": "theme-light" }), "the names never change");
        let slots = json!({ "light": palette(find_builtin("gruvbox").unwrap().variant(false).unwrap(), "gruvbox"),
                            "dark": palette(find_builtin("tokyo-night").unwrap().variant(true).unwrap(), "tokyo-night") });
        let light = rig.wear(&slots, "light");
        assert!(same(light["resolved"]["pacific.window"].as_str().unwrap(), "#fbf1c7"), "{}", light["resolved"]["pacific.window"]);
        let dark = rig.wear(&slots, "dark");
        assert!(same(dark["resolved"]["pacific.window"].as_str().unwrap(), "#1a1b26"));
        let dracula = rig.wear(&slots_of(&find_builtin("dracula").unwrap()), "light");
        assert_eq!(dracula["current"], "theme-light");
        let own_light = rig.wear(&json!({}), "light");
        assert_eq!(dracula["asked"], own_light["asked"], "an empty slot is Pacific's");
        assert_ne!(rig.wear(&slots_of(&find_builtin("dracula").unwrap()), "dark")["asked"], pacific["asked"]);
    }

    #[test]
    fn the_tabs_card_stands_out_from_the_window_in_every_theme() {
        let rig = Rig::new();
        rig.app.host.shared("theme_check.keys", Value::Nil).set(json_value(&json!(["pacific.window", "pacific.inset.bg", "pacific.sidebar.bg"])));
        let mut same = Vec::new();
        for theme in builtin() {
            let slots = slots_of(&theme);
            for v in &theme.variants {
                let kind = if v.appearance.is_dark() { "dark" } else { "light" };
                let asked = &rig.wear(&slots, kind)["asked"];
                let window = color(&asked["pacific.window"]);
                assert_eq!(color(&asked["pacific.sidebar.bg"]).a, 0, "{}: the sidebar has the window's colour", v.name);
                let card = color(&asked["pacific.inset.bg"]).blend_over(window);
                let apart = card.r.abs_diff(window.r).max(card.g.abs_diff(window.g)).max(card.b.abs_diff(window.b));
                if apart < 4 {
                    same.push(format!("{} ({kind}): the window {window}, the card {card}", v.name));
                }
            }
        }
        assert!(same.is_empty(), "{}", same.join("\n"));
    }

    #[test]
    fn a_theme_can_colour_the_sidebar_and_else_it_has_the_window_s() {
        let rig = Rig::new();
        let mut nord = palette(find_builtin("nord").unwrap().variant(true).unwrap(), "nord");
        let plain = rig.wear(&json!({ "dark": nord }), "dark");
        assert!(plain["written"].as_object().unwrap().get("pacific.sidebar.bg").is_none(), "{}", plain["written"]["pacific.sidebar.bg"]);
        nord["sidebar"] = json!("#223344");
        let own = rig.wear(&json!({ "dark": nord }), "dark");
        assert!(same(own["resolved"]["pacific.sidebar.bg"].as_str().unwrap(), "#223344"), "{}", own["resolved"]["pacific.sidebar.bg"]);
    }

    fn terminal_colors(rig: &Rig) -> (Option<String>, Vec<Option<String>>) {
        let colors = zgx::terminal::TerminalColors::of(rig.app.ui.theme().root());
        let hex = |c: Option<zgx::scene::Color>| c.map(|zgx::scene::Color(r, g, b, _)| format!("#{r:02x}{g:02x}{b:02x}"));
        (hex(colors.foreground), colors.ansi.iter().map(|c| hex(*c)).collect())
    }

    #[test]
    fn pacific_s_own_themes_give_the_terminal_their_colours_dark_light_dark() {
        let rig = Rig::new();
        let pacific = builtin().into_iter().find(|b| b.id == "pacific").expect("Pacific's own themes");
        let list: Vec<Json> = pacific.variants.iter().map(|v| palette(v, "pacific")).collect();
        rig.app
            .host
            .shared("themes.library", Value::Nil)
            .set(json_value(&json!({ "state": "ready", "list": list, "entries": [], "chosen": {} })));
        let mut seen = Vec::new();
        for kind in ["dark", "light", "dark"] {
            let report = rig.wear(&json!({}), kind);
            assert_eq!(report["current"], format!("theme-{kind}"));
            let v = pacific.variant(kind == "dark").unwrap();
            let window = v.colors.background;
            let (foreground, ansi) = terminal_colors(&rig);
            let foreground = foreground.unwrap_or_else(|| panic!("{kind}: no terminal text colour"));
            assert!(same(&foreground, &v.colors.text.to_string()), "{kind}: the terminal's text is the theme's: {foreground}");
            for (n, c) in ansi.iter().enumerate() {
                let c = c.as_ref().unwrap_or_else(|| panic!("{kind}: terminal.ansi.{n} unset"));
                let dim = if kind == "dark" { n == 0 || n == 8 } else { n == 7 || n == 15 };
                let reads = color(&json!(c)).contrast(window);
                assert!(reads >= if dim { 2.99 } else { 4.49 }, "{kind}: terminal.ansi.{n} {c} reads {reads:.2}:1 on {window}");
            }
            seen.push(foreground);
        }
        assert_ne!(seen[0], seen[1], "light's terminal text isn't dark's");
        assert_eq!(seen[0], seen[2], "back in dark, dark's again");
    }

    #[test]
    fn wearing_a_theme_and_going_back_restores_pacific_s_colours() {
        let rig = Rig::new();
        for kind in ["dark", "light"] {
            let before = rig.wear(&json!({}), kind);
            let theme = rig.wear(&slots_of(&find_builtin("github").unwrap()), kind);
            assert_ne!(theme["asked"]["text.primary"], before["asked"]["text.primary"], "GitHub's text isn't Pacific's");
            assert_ne!(theme["asked"]["pacific.syntax.keyword"], before["asked"]["pacific.syntax.keyword"]);
            let after = rig.wear(&json!({}), kind);
            assert_eq!(after["asked"], before["asked"], "every role back as Pacific's ({kind})");
        }
    }

    #[test]
    fn other_palettes_keep_their_dark_glass_field_washes() {
        let rig = Rig::new();
        let mut worn = Vec::new();
        for theme in builtin().into_iter().filter(|b| b.id != "pacific") {
            if let Some(v) = theme.variant(true) {
                worn.push((v.name.clone(), rig.wear(&slots_of(&theme), "dark")));
            }
        }
        for (what, report) in &worn {
            let rest = color(&report["asked"]["pacific.field.glass"]);
            let hover = color(&report["asked"]["pacific.field.glass_hover"]);
            for (state, c) in [("rest", rest), ("hover", hover)] {
                assert!(c.a <= 0x20, "{what}: a field on glass ({state}) is a wash, not a slab: {c}");
                let ink = (c.r as u32 + c.g as u32 + c.b as u32) / 3;
                assert!(ink >= 0x80, "{what}: a field on glass ({state}) is a wash of the light ink: {c}");
            }
            assert!(hover.a > rest.a, "{what}: it lifts under the pointer: {rest} → {hover}");
        }
    }

    #[test]
    fn pacific_resolves_the_measured_palette_and_metrics_in_both_schemes() {
        let reference: Json = serde_json::from_str(include_str!("../docs/design-tokens.json")).unwrap();
        let groups = reference.as_object().unwrap();
        let variables: std::collections::BTreeSet<_> = groups.values()
            .flat_map(|rows| rows.as_array().unwrap())
            .map(|row| {
                assert!(!row["mapping"].as_str().unwrap().is_empty());
                row["variable"].as_str().unwrap()
            })
            .collect();
        assert_eq!(variables.len(), 543);
        let palette = reference["Palette"].as_array().unwrap();
        assert_eq!(palette.len(), 111);
        let metrics = json!({
            "font.sans": "Inter", "font.mono": "Geist Mono",
            "font.weight.regular": 450, "font.weight.medium": 500, "font.weight.semibold": 560, "font.weight.bold": 700,
            "font.size.xs": 11, "font.size.sm": 12, "font.size.md": 13, "font.size.lg": 14,
            "font.size.xl": 18, "font.size.xxl": 22, "font.size.xxxl": 26,
            "pacific.prose.size": 13, "pacific.prose.line": 19.5, "pacific.display.size": 26,
            "border.width": 0.5, "space.1": 4, "radius.md": 6, "radius.lg": 8, "radius.xl": 12,
            "control.height.xs": 24, "control.height.sm": 28, "control.height": 32, "control.height.lg": 44,
            "pacific.field.height": 28, "pacific.menu.row": 28, "pacific.palette.row": 40,
            "icon.size.xs": 12, "icon.size.sm": 14, "icon.size.md": 16, "icon.size.lg": 18,
            "motion.duration.fast": 150, "motion.duration.normal": 200, "motion.duration.slow": 300,
            "motion.duration.slower": 500, "motion.ease.standard": "cubicBezier(0.4, 0, 0.2, 1)"
        });
        let aliases = [
            ("background", "pacific.window"), ("glass.tint", "pacific.window"),
            ("pacific.inset.bg", "surface.base"), ("pacific.inset.active", "surface.base"),
            ("pacific.inset.inactive", "surface.base"), ("pacific.panel.tint", "surface.base"),
            ("pacific.field.glass", "surface.sunken"), ("pacific.field.glass_hover", "surface.raised.hover"),
            ("pacific.settings.card", "surface.raised"), ("pacific.settings.tint", "surface.raised"),
            ("pacific.composer.solid", "surface.sunken"), ("pacific.composer.tint", "surface.sunken"),
            ("menu.bg", "surface.overlay"), ("popover.bg", "surface.overlay"),
            ("pacific.menu.solid", "surface.overlay"), ("pacific.menu.tint", "surface.overlay"),
            ("pacific.accents.default", "accent"), ("pacific.accented.ink", "accent"),
        ];
        let mut keys: Vec<_> = palette.iter().map(|row| row["mapping"].clone()).collect();
        keys.extend(metrics.as_object().unwrap().keys().map(|key| json!(key)));
        keys.extend(aliases.iter().map(|(key, _)| json!(key)));
        let shadows = ["pacific.menu.shadow", "pacific.dialog.shadow", "pacific.composer.shadow"];
        keys.extend(shadows.iter().map(|key| json!(key)));
        let rig = Rig::new();
        rig.app.host.shared("theme_check.keys", Value::Nil).set(json_value(&Json::Array(keys)));
        let slots = slots_of(&find_builtin("pacific").unwrap());
        for kind in ["dark", "light", "dark"] {
            let report = rig.wear(&slots, kind);
            assert_eq!(rig.app.error(), None);
            let got = &report["asked"];
            for row in palette {
                let key = row["mapping"].as_str().unwrap();
                let expected = row.get(kind).unwrap_or(&row["dark"]);
                assert_eq!(color(&got[key]), color(expected), "{kind} {key}");
            }
            for (key, expected) in metrics.as_object().unwrap() {
                if expected.is_number() {
                    assert_eq!(got[key].as_f64(), expected.as_f64(), "{kind} {key}");
                } else {
                    assert_eq!(&got[key], expected, "{kind} {key}");
                }
            }
            for (key, target) in aliases {
                assert_eq!(got[key], got[target], "{kind} {key}");
            }
            let blurs = if kind == "dark" { [8., 8., 8.] } else { [18., 48., 12.] };
            for (key, blur) in shadows.into_iter().zip(blurs) {
                assert_eq!(got[key].as_array().unwrap().len(), 3, "{kind} {key}");
                assert_eq!(got[key][0]["blur"].as_f64(), Some(blur), "{kind} {key}");
            }
            for (field, key) in [("background", "pacific.window"), ("card", "surface.raised"), ("text", "text.primary"),
                                 ("muted", "text.secondary"), ("faint", "text.tertiary"), ("accent", "accent")] {
                assert_eq!(color(&slots[kind][field]), color(&got[key]), "{kind} {field}");
            }
        }
    }
}
