use zgx::scene::Rect;
use zgx_script::testing::TestApp;

pub(crate) const TAB: &str = "#session-tabs >> .panel-tab";

pub(crate) trait Sides {
    fn every(&mut self, selector: &str) -> Vec<Rect>;
    fn widest(&mut self, selector: &str) -> Rect {
        self.every(selector).into_iter().max_by(|a, b| a.width.total_cmp(&b.width)).unwrap_or_default()
    }
    fn side(&mut self) -> Rect {
        self.widest(".panel-pane")
    }
    fn tab_count(&mut self) -> usize {
        self.every(TAB).len()
    }
}

impl Sides for TestApp {
    fn every(&mut self, selector: &str) -> Vec<Rect> {
        let target = zgx_script::driver::parse(selector).expect("a selector");
        let _ = self.find("#shell");
        let found = zgx_script::driver::find_all(&self.ui, &self.handle, &target).unwrap_or_default();
        let scene = self.ui.scene.borrow();
        found.into_iter().filter(|&id| scene.layout_visible(id)).map(|id| scene.bounds(id)).collect()
    }
}
