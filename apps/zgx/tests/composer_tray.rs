use std::path::PathBuf;

use zgx::scene::NodeKind;
use zgx_script::{ScriptHost, Value, testing::TestApp};

#[test]
fn composer_card_has_no_border_or_wallpaper_footer() {
    let ui = std::env::var_os("PACIFIC_ZGX_TEST_UI")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui"));
    let mut app = TestApp::new(move |runtime| {
        ScriptHost::new(runtime, ui.join("composer_place_fixture.luau"))
    });
    app.ui.scene.borrow_mut().resize(900., 420.);
    for art in [true, false] {
        app.host.set_state("test_place_art", Value::Bool(art)).unwrap();
        app.frames(30);
        assert_eq!(app.error(), None);
        assert!(app.find(".composer-tray").is_none());
        let id = app.find(".composer-card").expect("single composer card");
        let scene = app.ui.scene.borrow();
        let rect = scene.transformed_bounds(id);
        assert!((rect.height - 116.).abs() < 0.5, "{rect:?}");
        let quad = match scene.kind(id) {
            NodeKind::Quad(quad) | NodeKind::Panel { quad, .. } => quad,
            other => panic!("the composer paints no box: {other:?}"),
        };
        assert_eq!(quad.radius, 8.);
        assert_eq!(quad.border_width, 0.);
        if let Some(s) = quad.decoration.as_ref().and_then(|d| d.border_widths) {
            assert_eq!([s.top, s.right, s.bottom, s.left], [0.; 4]);
        }
    }
}
