use crate::app::AppState;
use crate::domain::file_pair::walk_and_pair;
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
    (dir, load(&left, &right))
}

fn load(left: &std::path::Path, right: &std::path::Path) -> AppState {
    let pairs = walk_and_pair(left, right, false, RenameLimit::Fixed(0)).expect("walk");
    let mut state = AppState::new_for_test(pairs);
    // egui's embedded fonts have no Nerd Font glyphs.
    state.settings.behavior.use_nerdfont_icons = false;
    state
}

/// Renders `show` in a left panel, as the app's sidebar does.
fn harness<'a>(
    state: AppState,
    mut show: impl FnMut(&mut egui::Ui, &mut AppState) + 'a,
) -> Harness<'a, AppState> {
    Harness::builder()
        // The 300px panel plus kittest's 8px margins; the small fixture fits.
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

/// A review of `n` modified files, 20 per directory.
fn many_files(n: usize) -> (tempfile::TempDir, AppState) {
    let dir = tempfile::tempdir().expect("tempdir");
    for side in ["left", "right"] {
        for i in 0..n {
            let path = dir.path().join(format!("{side}/d{:03}/f{i:05}.rs", i / 20));
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, format!("{side}\n")).expect("write");
        }
    }
    let state = load(&dir.path().join("left"), &dir.path().join("right"));
    (dir, state)
}

fn label_top(harness: &Harness<'_, AppState>, label: &str) -> f32 {
    harness.get_by_label(label).rect().top()
}

#[test]
fn ticking_a_checkbox_reviews_without_selecting() {
    let (_dir, state) = fixture();
    let lib = file_index(&state, "src/lib.rs");
    let selected = state.selected_file();
    assert_ne!(selected, lib);
    let mut harness = harness(state, crate::ui::file_list::show);
    let row = harness.get_by_label("lib.rs").rect();
    harness
        .get_all_by_role(egui::accesskit::Role::CheckBox)
        .find(|cb| cb.rect().y_range().contains(row.center().y))
        .expect("lib.rs checkbox")
        .click();
    harness.run();
    assert!(harness.state().is_reviewed(lib));
    assert_eq!(harness.state().selected_file(), selected);
}

#[test]
fn clicking_a_dir_collapses_it() {
    let (_dir, state) = fixture();
    let mut harness = harness(state, crate::ui::file_list::show);
    harness.get_by_label("src/").click();
    harness.run();
    assert!(harness.query_by_label("lib.rs").is_none());
    assert!(harness.query_by_label("gone.txt").is_some());
}

#[test]
fn excluding_a_dir_from_its_menu_leaves_no_gap() {
    let (_dir, state) = fixture();
    let mut harness = harness(state, crate::ui::file_list::show);
    let pitch = label_top(&harness, "new.rs") - label_top(&harness, "lib.rs");
    harness.get_by_label("docs/").click_secondary();
    harness.run();
    harness.get_by_label("Exclude docs/").click();
    harness.run();
    assert!(harness.query_by_label("gone.txt").is_none());
    assert!(harness.query_by_label("docs/").is_none());
    // logo.bin is now directly above src/.
    assert_eq!(
        label_top(&harness, "src/") - label_top(&harness, "logo.bin"),
        pitch
    );
}

/// The fixture's rows top to bottom: files, dirs and a binary file's pill.
const FIXTURE_ROWS: [&str; 8] = [
    "README.md",
    "assets/",
    "logo.bin",
    "docs/",
    "gone.txt",
    "src/",
    "lib.rs",
    "new.rs",
];

fn assert_uniform_pitch(harness: &Harness<'_, AppState>, pitch: f32, context: &str) {
    for pair in FIXTURE_ROWS.windows(2) {
        let gap = label_top(harness, pair[1]) - label_top(harness, pair[0]);
        assert_eq!(gap, pitch, "{} → {} ({context})", pair[0], pair[1]);
    }
}

/// As measured on the pre-virtualization sidebar: 20px rows (egui's interact
/// height) until the font outgrows them, plus 3px spacing.
#[test]
fn row_pitch_follows_font_size() {
    for (size, pitch) in [(9.0, 23.0), (14.0, 23.0), (28.0, 34.0)] {
        let (_dir, mut state) = fixture();
        state.settings.font.size = size;
        let harness = harness(state, crate::ui::file_list::show);
        assert_uniform_pitch(&harness, pitch, &format!("font size {size}"));
    }
}

/// A face with a tall line height overflows rows; it must not move them.
#[test]
fn rows_too_tall_for_their_slot_stay_in_place() {
    let (_dir, state) = fixture();
    let mut harness = harness(state, crate::ui::file_list::show);
    let pitch = label_top(&harness, "new.rs") - label_top(&harness, "lib.rs");
    let mut fonts = egui::FontDefinitions::default();
    for data in fonts.font_data.values_mut() {
        std::sync::Arc::make_mut(data).tweak.scale = 1.6;
    }
    fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default()
        .insert(0, "Hack".to_owned());
    harness.ctx.set_fonts(fonts);
    harness.run();
    assert!(
        harness.get_by_label("lib.rs").rect().height() > pitch,
        "labels overflow"
    );
    assert_uniform_pitch(&harness, pitch, "tall font");
}

#[test]
fn selecting_a_far_file_scrolls_it_into_view() {
    let (_dir, state) = many_files(300);
    let last = state.file_pairs.len() - 1;
    let mut harness = harness(state, crate::ui::file_list::show);
    assert!(harness.query_by_label("f00000.rs").is_some());
    assert!(
        harness.query_by_label("f00299.rs").is_none(),
        "rows below are culled"
    );
    harness.state_mut().select_file(last);
    harness.run();
    assert!(harness.query_by_label("f00299.rs").is_some());
    assert!(harness.query_by_label("f00000.rs").is_none());
}

#[test]
fn a_dir_menu_closes_when_its_row_scrolls_away() {
    let (_dir, state) = many_files(300);
    let last = state.file_pairs.len() - 1;
    let mut harness = harness(state, crate::ui::file_list::show);
    harness.get_by_label("d000/").click_secondary();
    harness.run();
    assert!(harness.query_by_label("Exclude d000/").is_some());
    harness.state_mut().select_file(last);
    harness.run();
    assert!(harness.query_by_label("Exclude d000/").is_none());
    harness.state_mut().select_file(0);
    harness.run();
    assert!(harness.query_by_label("d000/").is_some());
    assert!(
        harness.query_by_label("Exclude d000/").is_none(),
        "closed, not just culled"
    );
}

#[test]
fn selecting_a_file_in_a_collapsed_dir_leaves_the_scroll_alone() {
    let (_dir, state) = many_files(300);
    let last = state.file_pairs.len() - 1;
    let mut harness = harness(state, crate::ui::file_list::show);
    harness.get_by_label("d000/").click();
    harness.run();
    harness.state_mut().select_file(last);
    harness.run();
    let anchor = label_top(&harness, "f00299.rs");
    // File 0 is inside the collapsed d000/: no row to scroll to.
    harness.state_mut().select_file(0);
    harness.run();
    assert!(harness.query_by_label("f00000.rs").is_none());
    assert_eq!(label_top(&harness, "f00299.rs"), anchor);
}

#[test]
fn a_row_cut_by_the_viewport_edge_is_still_clickable() {
    let (_dir, state) = many_files(300);
    let mut harness = harness(state, crate::ui::file_list::show);
    let first = harness.get_by_label("d000/").rect();
    harness.get_by_label("f00005.rs").hover();
    harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -6.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Trackpad,
        modifiers: egui::Modifiers::NONE,
    });
    harness.run();
    let cut = harness.get_by_label("d000/").rect();
    assert_eq!(
        cut.top(),
        first.top() - 6.0,
        "first row partly scrolled out"
    );
    harness.get_by_label("d000/").click();
    harness.run();
    assert!(
        harness.query_by_label("f00000.rs").is_none(),
        "d000/ collapsed"
    );
}

fn label_centre(harness: &Harness<'_, AppState>, label: &str) -> f32 {
    harness.get_by_label(label).rect().center().y
}

/// How many of `many_files(300)`'s rows are drawn above and below `label`.
fn rows_around(harness: &Harness<'_, AppState>, label: &str) -> (usize, usize) {
    let centre = label_centre(harness, label);
    let names = (0..300)
        .map(|i| format!("f{i:05}.rs"))
        .chain((0..15).map(|d| format!("d{d:03}/")));
    let drawn = names.filter_map(|name| harness.query_by_label(&name).map(|n| n.rect().center().y));
    drawn.fold((0, 0), |(above, below), y| {
        (
            above + usize::from(y < centre),
            below + usize::from(y > centre),
        )
    })
}

#[test]
fn selecting_a_middle_file_centres_it() {
    let (_dir, state) = many_files(300);
    let middle = file_index(&state, "d007/f00150.rs");
    let mut harness = harness(state, crate::ui::file_list::show);
    harness.state_mut().select_file(middle);
    harness.run();
    let (above, below) = rows_around(&harness, "f00150.rs");
    assert!(
        above > 3 && above.abs_diff(below) <= 1,
        "{above} above, {below} below"
    );
}

/// A keybind selects before the sidebar draws, so a dir click can land in the
/// same frame; the scroll must follow the rows the click leaves behind.
#[test]
fn a_selection_and_a_dir_toggle_in_one_frame_still_centre_it() {
    let (_dir, state) = many_files(300);
    let middle = file_index(&state, "d007/f00150.rs");
    let mut harness = harness(state, crate::ui::file_list::show);
    let pos = harness.get_by_label("d000/").rect().center();
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    harness.event(egui::Event::PointerMoved(pos));
    harness.event(button(true));
    harness.step();
    // The click completes on release, in the frame the keybind selects.
    harness.state_mut().select_file(middle);
    harness.event(button(false));
    // The re-aimed scroll starts a frame later and animates over a few more.
    harness.run_steps(8);
    assert!(
        !harness.state().file_tree().rows().iter().any(|r| matches!(
            r.kind,
            crate::domain::file_tree::FlatEntryKind::File { file_idx: 0, .. }
        )),
        "d000/ collapsed"
    );
    let (above, below) = rows_around(&harness, "f00150.rs");
    assert!(
        above > 3 && above.abs_diff(below) <= 1,
        "{above} above, {below} below"
    );
}

/// A row below the centre would move up if a click re-centred it.
#[test]
fn clicking_a_row_does_not_recentre_it() {
    let (_dir, state) = many_files(300);
    let mut harness = harness(state, crate::ui::file_list::show);
    let (_, below) = rows_around(&harness, "f00010.rs");
    assert!(below < 3, "f00010.rs is in the lower part of the viewport");
    let top = label_top(&harness, "f00010.rs");
    harness.get_by_label("f00010.rs").click();
    harness.run();
    assert_eq!(harness.state().selected_file(), 10);
    assert_eq!(label_top(&harness, "f00010.rs"), top);
}

/// The rect of `text` painted on `row` in the last frame.
fn painted_text_rect(harness: &Harness<'_, AppState>, text: &str, row: egui::Rect) -> egui::Rect {
    harness
        .output()
        .shapes
        .iter()
        .find_map(|clipped| {
            match &clipped.shape {
                egui::Shape::Text(t) if t.galley.text() == text => {
                    Some(t.galley.rect.translate(t.pos.to_vec2()))
                }
                _ => None,
            }
            .filter(|rect| rect.y_range().contains(row.center().y))
        })
        .expect("painted text")
}

#[test]
fn a_truncated_name_stops_short_of_its_stats() {
    const NAME: &str = "a_file_name_far_too_long_to_fit_in_the_sidebar_next_to_its_stats.rs";
    let dir = tempfile::tempdir().expect("tempdir");
    let (left, right) = (dir.path().join("left"), dir.path().join("right"));
    std::fs::create_dir_all(&left).expect("mkdir");
    std::fs::create_dir_all(&right).expect("mkdir");
    std::fs::write(left.join(NAME), "old\n".repeat(1000)).expect("write");
    std::fs::write(right.join(NAME), "new\n".repeat(1200)).expect("write");
    let mut harness = harness(load(&left, &right), crate::ui::file_list::show);

    let name = harness.get_by_label(NAME).rect();
    let gap = painted_text_rect(&harness, "+1200", name).left() - name.right();
    // Elision cuts whole glyphs, so the name may stop up to one glyph short.
    let spacing = egui::Spacing::default().item_spacing.x;
    let font = egui::TextStyle::Body.resolve(&harness.ctx.global_style());
    let glyph = harness.ctx.fonts_mut(|f| f.glyph_width(&font, 'a'));
    assert!(
        (spacing..spacing + glyph).contains(&gap),
        "name ends {gap}px before the stats"
    );

    harness.get_by_label(NAME).hover();
    harness.run();
    assert_eq!(
        harness.query_all_by_label(NAME).count(),
        2,
        "the full name shows in a tooltip"
    );
}

#[test]
fn a_row_without_stats_does_not_widen_the_panel() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("tempdir");
    for (side, mode) in [("left", 0o644), ("right", 0o755)] {
        let script = dir.path().join(side).join("mode_only.sh");
        std::fs::create_dir_all(script.parent().expect("parent")).expect("mkdir");
        std::fs::write(&script, "same\n").expect("write");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }
    let state = load(&dir.path().join("left"), &dir.path().join("right"));
    let harness = harness(state, crate::ui::file_list::show);

    assert!(harness.query_by_label("mode_only.sh").is_some());
    // The panel's background is the widest thing painted.
    let widths = harness
        .output()
        .shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Rect(r) => Some(r.rect.width()),
            _ => None,
        });
    assert_eq!(widths.fold(0.0, f32::max), 300.0);
}

/// `a.txt` with 300 added lines `hit 000`.. and `b.txt` with one, searched
/// for "hit" in the search panel.
fn search_harness<'a>() -> (tempfile::TempDir, Harness<'a, AppState>) {
    use crate::domain::search::{FileMatches, SearchResults, SearchableFileData};
    let dir = tempfile::tempdir().expect("tempdir");
    let (left, right) = (dir.path().join("left"), dir.path().join("right"));
    std::fs::create_dir_all(&left).expect("mkdir");
    std::fs::create_dir_all(&right).expect("mkdir");
    let lines = (0..300).map(|i| format!("hit {i:03}")).collect::<Vec<_>>();
    let lines = lines.join("\n");
    std::fs::write(right.join("a.txt"), lines).expect("write");
    std::fs::write(right.join("b.txt"), "hit b\n").expect("write");
    let mut state = load(&left, &right);
    state.search.query = "hit".into();
    let files = state
        .diff_cache
        .iter()
        .map(|(&i, d)| FileMatches::search(i, SearchableFileData::from_diff_data(d), "hit"))
        .collect();
    state
        .search
        .apply_background_results("hit", SearchResults::new(files), |_| false);
    let harness = harness(state, |ui, state| {
        crate::ui::search_panel::show(ui, state, false);
    });
    (dir, harness)
}

/// Where `text` was painted in the last frame, if it was.
fn painted(harness: &Harness<'_, AppState>, text: &str) -> Option<egui::Rect> {
    harness
        .output()
        .shapes
        .iter()
        .find_map(|clipped| match &clipped.shape {
            egui::Shape::Text(t) if t.galley.text() == text => {
                Some(t.galley.rect.translate(t.pos.to_vec2()))
            }
            _ => None,
        })
}

fn click_at(harness: &mut Harness<'_, AppState>, pos: egui::Pos2) {
    harness.event(egui::Event::PointerMoved(pos));
    for pressed in [true, false] {
        harness.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
    }
    harness.run();
}

#[test]
fn clicking_a_search_result_selects_it() {
    let (_dir, mut harness) = search_harness();
    let row = painted(&harness, "hit 003").expect("row drawn");
    click_at(&mut harness, row.center());
    assert_eq!(harness.state().search.current_index(), Some(3));
    assert!(
        painted(&harness, "hit 299").is_none(),
        "rows below the viewport are culled"
    );
}

#[test]
fn collapsing_a_search_group_moves_the_next_up() {
    let (_dir, mut harness) = search_harness();
    let row = |h: &Harness<'_, AppState>, text| painted(h, text).expect(text).top();
    let pitch = row(&harness, "hit 001") - row(&harness, "hit 000");
    let a = painted(&harness, "a.txt").expect("header drawn");
    assert!(painted(&harness, "b.txt").is_none(), "far below");
    click_at(&mut harness, a.center());
    assert!(painted(&harness, "hit 000").is_none(), "a.txt collapsed");
    assert_eq!(row(&harness, "b.txt") - a.top(), pitch);
}

#[test]
fn navigating_to_a_far_search_result_centres_it() {
    let (_dir, mut harness) = search_harness();
    harness.state_mut().search.select(149);
    harness.state_mut().search.next_match();
    harness.run();
    let centre = painted(&harness, "hit 150")
        .expect("scrolled into view")
        .center()
        .y;
    let (above, below) = (0..300)
        .filter_map(|i| painted(&harness, &format!("hit {i:03}")))
        .fold((0, 0), |(above, below), r| {
            let y = r.center().y;
            (
                above + usize::from(y < centre),
                below + usize::from(y > centre),
            )
        });
    assert!(
        above > 3 && above.abs_diff(below) <= 1,
        "{above} above, {below} below"
    );
}

#[test]
fn a_search_row_cut_by_the_viewport_edge_is_still_clickable() {
    let (_dir, mut harness) = search_harness();
    let first = painted(&harness, "a.txt").expect("header drawn");
    harness.hover_at(painted(&harness, "hit 005").expect("row drawn").center());
    harness.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -6.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Trackpad,
        modifiers: egui::Modifiers::NONE,
    });
    harness.run();
    let cut = painted(&harness, "a.txt").expect("header still drawn");
    assert_eq!(cut.top(), first.top() - 6.0, "header partly scrolled out");
    click_at(&mut harness, egui::pos2(cut.center().x, cut.bottom() - 1.0));
    assert!(painted(&harness, "hit 000").is_none(), "a.txt collapsed");
}

#[test]
fn clicking_an_expanded_header_jumps_to_its_first_result() {
    let (_dir, mut harness) = search_harness();
    harness.state_mut().search.select(5);
    let a = painted(&harness, "a.txt").expect("header drawn");
    click_at(&mut harness, a.center());
    assert_eq!(harness.state().search.current_index(), Some(0));
    assert!(painted(&harness, "hit 000").is_none(), "a.txt collapsed");
}

#[test]
fn navigating_into_a_collapsed_group_expands_it() {
    let (_dir, mut harness) = search_harness();
    let a = painted(&harness, "a.txt").expect("header drawn");
    click_at(&mut harness, a.center());
    assert!(painted(&harness, "hit 001").is_none(), "a.txt collapsed");
    harness.state_mut().search.next_match();
    harness.run();
    assert!(painted(&harness, "hit 001").is_some(), "a.txt expanded");
}

#[test]
fn only_visible_search_rows_become_widgets() {
    let (_dir, harness) = search_harness();
    let widgets = harness.query_all(egui_kittest::kittest::By::new()).count();
    assert!(widgets < 60, "{widgets} widgets for 301 result rows");
}

#[test]
fn clicking_a_collapsed_header_expands_without_jumping() {
    let (_dir, mut harness) = search_harness();
    let a = painted(&harness, "a.txt").expect("header drawn");
    click_at(&mut harness, a.center());
    harness.state_mut().search.select(300); // b.txt's match
    click_at(&mut harness, a.center());
    assert!(painted(&harness, "hit 000").is_some(), "a.txt expanded");
    assert_eq!(harness.state().search.current_index(), Some(300));
}
