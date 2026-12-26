use zgx::scene::{NodeId, NodeKind, Rect};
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
fn top_bar_popovers_keep_four_points_to_the_visible_edge_when_the_window_moves() {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui/shell_fixture.luau");
    let mut app = TestApp::new(|runtime| {
        let host = ScriptHost::new(runtime, path);
        host.shared("platform", "macos");
        host
    });
    let size = app.ui.signal((1240., 820.));
    app.host.window_size(size.clone());
    app.ui.scene.borrow_mut().resize(1240., 820.);
    app.frames(30);
    app.click("#shell-sidebar >> role:button \"Fix the build\"");
    app.frames(30);

    for name in ["Sidebar view options", "New Tab"] {
        let button = format!("role:button \"{name}\"");
        let dialog = format!("role:dialog \"{name}\"");
        app.ui.set_popup_screens(vec![Rect::new(0., 0., 1240., 820.)]);
        app.frames(5);
        app.click(&button);
        app.frames(30);
        for screen in [
            Rect::new(0., 0., 1240., 820.),
            Rect::new(-357., -190., 1920., 1080.),
            Rect::new(0., 0., 1240., 460.),
        ] {
            let h = screen.height.min(820.);
            size.set((1240., h));
            app.ui.scene.borrow_mut().resize(1240., h);
            app.ui.set_popup_screens(vec![screen]);
            app.frames(30);

            let btn = app.bounds(&button);
            let id = app.find(&dialog).expect("the menu stays open");
            let scene = app.ui.scene.borrow();
            let panel = scene.transformed_bounds(id);
            let quad = match scene.kind(id) {
                NodeKind::Panel { quad, .. } | NodeKind::Quad(quad) => quad,
                _ => panic!("{name}: missing panel"),
            };
            // The native window includes the shadow. Only the panel body defines the gap.
            let visible = quad.body_bounds(panel);
            assert!((visible.y - btn.y - btn.height - 4.).abs() <= 0.5, "{name}: {btn:?} to {visible:?}");
            assert!((visible.x - btn.x).abs() <= 0.5, "{name}: {btn:?} to {visible:?}");
            assert_eq!(quad.border_width, 0.5);
            assert_eq!(quad.radius, 8.);
            let mut root = id;
            while !scene.is_popup(root) {
                root = scene.parent(root).expect("a native popup root");
            }
            let bounds = scene.popup_bounds(root).expect("native window frame");
            assert!(bounds.y >= screen.y, "{name}: AppKit would clamp {bounds:?} below {screen:?}");
            assert!((bounds.y - quad.paint_bounds(panel).y).abs() <= 0.5, "{name}: unexpected margin above the shadow");
            assert!(visible.y + visible.height <= screen.y + screen.height, "{name}: {visible:?} beyond {screen:?}");
        }
        app.key(zgx::input::Key::Escape);
        app.frames(20);
    }
    assert_eq!(app.error(), None);
}
