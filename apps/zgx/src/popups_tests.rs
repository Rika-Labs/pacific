use zgx::scene::NodeId;
use zgx_script::{ScriptHost, testing::TestApp};

fn mount() -> TestApp {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui/shell_fixture.luau");
    let app = TestApp::new(|runtime| ScriptHost::new(runtime, path));
    app.ui.set_popup_screens(vec![zgx::scene::Rect::new(0., 0., 1240., 820.)]);
    app.ui.scene.borrow_mut().resize(1240., 820.);
    app.frames(30);
    assert_eq!(app.error(), None, "the shell failed");
    app
}

fn showing(app: &mut TestApp, target: &str, line: &str) -> bool {
    app.find(target).is_some() && app.tree().lines().any(|l| l.contains(line) && !l.contains(" hidden"))
}

fn overlay_of(app: &TestApp, node: NodeId) -> Option<NodeId> {
    let overlays: Vec<NodeId> = app.ui.portals().into_iter().map(|(_, overlay)| overlay).collect();
    let scene = app.ui.scene.borrow();
    let mut at = Some(node);
    while let Some(id) = at {
        if overlays.contains(&id) {
            return Some(id);
        }
        at = scene.parent(id);
    }
    None
}

const WORK_IN: &str = "role:menuitem \"Device\"";
const WORK_IN_LINE: &str = "menuitem \"Device\"";

#[test]
fn a_modal_opening_closes_the_popups_and_draws_over_them() {
    let mut app = mount();
    assert!(app.host.run_command("shell.new_thread"));
    app.frames(30);
    app.click("role:button \"Branch\"");
    app.frames(30);
    assert!(showing(&mut app, WORK_IN, WORK_IN_LINE), "the Work in panel opened\n{}", app.tree());
    let row = app.find(WORK_IN).unwrap();
    let r = app.ui.scene.borrow().transformed_bounds(row);
    let (x, y) = (r.x + r.width / 2., r.y + r.height / 2.);

    assert!(app.host.run_command("shell.palette"));
    app.frames(30);
    assert!(showing(&mut app, "#palette-search", "#palette-search"), "the palette opened");
    assert!(!showing(&mut app, WORK_IN, WORK_IN_LINE), "the Work in panel closed as the palette opened");
    let palette = app.find("#palette-search").unwrap();
    let palette = overlay_of(&app, palette).expect("the palette's overlay");
    let hit = app.ui.scene.borrow().hit_test(x, y).expect("something there");
    assert_eq!(overlay_of(&app, hit), Some(palette), "the palette is on top at ({x}, {y})");
    assert_eq!(app.error(), None);
}

#[test]
fn top_bar_popovers_on_macos_have_no_upward_shadow_bleed_that_appkit_would_clamp() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui/shell_fixture.luau");
    let mut app = TestApp::new(|runtime| {
        let host = ScriptHost::new(runtime, path);
        host.shared("platform", "macos");
        host
    });
    app.ui.set_popup_screens(vec![zgx::scene::Rect::new(0., 0., 1240., 820.)]);
    app.ui.scene.borrow_mut().resize(1240., 820.);
    app.frames(30);
    assert_eq!(app.error(), None, "the shell failed");

    let check = |app: &mut TestApp, button_sel: &str, dialog_sel: &str, label: &str| {
        let btn = app.bounds(button_sel);
        app.click(button_sel);
        app.frames(30);
        let dialog_node = app.find(dialog_sel).unwrap_or_else(|| panic!("{label}: dialog not found"));
        let dialog = app.ui.scene.borrow().transformed_bounds(dialog_node);
        assert!(
            dialog.y >= btn.y + btn.height && dialog.y <= btn.y + btn.height + 8.,
            "{label}: dialog {dialog:?} not directly below button {btn:?}"
        );
        let popup_root = {
            let scene = app.ui.scene.borrow();
            let mut cur = Some(dialog_node);
            let mut found = None;
            while let Some(id) = cur {
                if scene.is_popup(id) {
                    found = Some(id);
                    break;
                }
                cur = scene.parent(id);
            }
            found.unwrap_or_else(|| panic!("{label}: no popup root above dialog"))
        };
        let bounds = app.ui.scene.borrow().popup_bounds(popup_root).expect("popup bounds");
        assert!(
            bounds.y >= 0. && (bounds.y - dialog.y).abs() <= 2.,
            "{label}: popup_bounds {bounds:?} extends above dialog {dialog:?} (AppKit would clamp it down in fullscreen)"
        );
        app.key(zgx::input::Key::Escape);
        app.frames(20);
    };

    // 1. Top-left three-dots "Sidebar view options" popover
    check(&mut app, "role:button \"Sidebar view options\"", "role:dialog \"Sidebar view options\"", "sidebar view options");

    // 2. Tab strip "+" "New Tab" popover
    app.click("#shell-sidebar >> role:button \"Fix the build\"");
    app.frames(30);
    check(&mut app, "role:button \"New Tab\"", "role:dialog \"New Tab\"", "new tab menu");
    assert_eq!(app.error(), None);
}
