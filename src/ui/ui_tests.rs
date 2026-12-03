use crate::app::AppState;
use crate::domain::file_pair::walk_and_pair;
use crate::domain::review_state::ReviewState;
use crate::domain::settings::{RenameLimit, Settings};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;

fn fixture() -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (left, right) = (dir.path().join("left"), dir.path().join("right"));
    let write = |path: std::path::PathBuf, content: &[u8]| {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, content).expect("write");
    };
    write(left.join("README.md"), b"# Title\nold\n");
    write(right.join("README.md"), b"# Title\nnew\nmore\n");
    write(left.join("src/lib.rs"), b"fn a() {}\n");
    write(right.join("src/lib.rs"), b"fn a() {}\nfn b() {}\n");
    write(right.join("src/new.rs"), b"pub fn added() {}\n");
    write(left.join("docs/gone.txt"), b"bye\n");
    write(left.join("assets/logo.bin"), b"\x00\x01\x02");
    write(right.join("assets/logo.bin"), b"\x00\x01\x03");
    let pairs = walk_and_pair(&left, &right, false, RenameLimit::Fixed(0)).expect("walk");
    let review = ReviewState::new(pairs.iter().map(|p| p.relative_path.clone()).collect());
    let mut state = AppState::new_for_test(pairs, review);
    // egui's embedded fonts have no Nerd Font glyphs.
    state.settings.behavior.use_nerdfont_icons = false;
    (dir, state)
}

/// Renders `show` in a left panel, as the app's sidebar does.
fn harness<'a>(
    state: AppState,
    mut show: impl FnMut(&mut egui::Ui, &mut AppState) + 'a,
) -> Harness<'a, AppState> {
    Harness::builder()
        // The 300px panel plus kittest's 8px margins, tall enough not to scroll.
        .with_size(egui::vec2(316.0, 400.0))
        .with_pixels_per_point(1.0)
        .with_context_setup(|ctx| {
            crate::configure_visuals(ctx, &Settings::default());
            // As `load_fonts` does: the sidebar is monospace throughout.
            let mut fonts = egui::FontDefinitions::default();
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "Hack".to_owned());
            ctx.set_fonts(fonts);
        })
        // The file list's review checkboxes have no accessible name yet.
        .with_accessibility_check(false)
        .build_ui_state(
            move |ui, state| {
                egui::Panel::left("sidebar")
                    .exact_size(300.0)
                    .show(ui, |ui| show(ui, state));
            },
            state,
        )
}

fn file_index(state: &AppState, path: &str) -> usize {
    state
        .file_pairs
        .iter()
        .position(|p| p.relative_path == std::path::Path::new(path))
        .expect("fixture file")
}

#[test]
fn clicking_a_file_row_selects_it() {
    let (_dir, state) = fixture();
    let lib = file_index(&state, "src/lib.rs");
    assert_ne!(state.selected_file(), lib);
    let mut harness = harness(state, crate::ui::file_list::show);
    harness.get_by_label("lib.rs").click();
    harness.run();
    assert_eq!(harness.state().selected_file(), lib);
}
