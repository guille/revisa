use crate::app::AppState;
use crate::domain::fold::DiffMode;
use crate::ui::common;
use crate::ui::common::ns_label;
use eframe::egui;

/// Status-bar labels that only change on scroll/selection/fold transitions,
/// cached to skip the per-frame hunk-position segment walks.
#[derive(Default)]
pub struct StatusBarCache {
    /// (file, scroll_row, mode, viewport_rows, total_view_rows).
    /// Any fold mutation changes total_view_rows, so it captures fold state.
    hunk_key: Option<(usize, usize, DiffMode, usize, Option<usize>)>,
    hunk_label: String,
    /// (file, visible_count, reviewed_count).
    file_key: Option<(usize, usize, usize)>,
    file_label: String,
}

/// Render the status bar content inside a horizontal layout.
pub fn show(ui: &mut egui::Ui, state: &mut AppState, font_size: f32) {
    let nf = state.settings.behavior.use_nerdfont_icons;
    let muted = egui::Color32::from_rgb(0x8B, 0x94, 0x9E);
    let bright = egui::Color32::from_gray(0xCC);

    let icon = if state.sidebar_visible {
        common::icon_sidebar_shown(nf)
    } else {
        common::icon_sidebar_hidden(nf)
    };
    let btn = ui.button(
        egui::RichText::new(icon)
            .monospace()
            .strong()
            .size(font_size),
    );
    if btn.clicked() {
        state.sidebar_visible.toggle();
    }
    let toggle_kb = &state.settings.keybinds.toggle_sidebar;
    btn.on_hover_ui(|ui| {
        ui.label(format!("Toggle sidebar ({})", toggle_kb.display_string(nf)));
    });
    ui.add_space(common::PANEL_H_MARGIN);

    let vp_rows = state.viewport_rows().unwrap_or(30);
    let total_rows_cached = state
        .diff_cache
        .get(&state.selected_file())
        .map(|d| d.fold_state.total_view_rows(state.diff_mode));
    let hunk_key = (
        state.selected_file(),
        state.scroll_row(),
        state.diff_mode,
        vp_rows,
        total_rows_cached,
    );
    if state.status_bar_cache.hunk_key != Some(hunk_key) {
        state.status_bar_cache.hunk_label = hunk_label(state, vp_rows);
        state.status_bar_cache.hunk_key = Some(hunk_key);
    }
    let hunk_info = &state.status_bar_cache.hunk_label;

    if !hunk_info.is_empty() {
        ui.add(
            egui::Label::new(egui::RichText::new(hunk_info).size(font_size).color(bright))
                .selectable(false),
        );
    }

    if let Some(stat) = state
        .diff_stats
        .get(state.selected_file())
        .copied()
        .flatten()
        && (stat.added > 0 || stat.deleted > 0)
    {
        ns_label(ui, egui::RichText::new(" · ").color(muted).size(font_size));
        if stat.added > 0 {
            ns_label(
                ui,
                egui::RichText::new(format!("+{}", stat.added))
                    .size(font_size)
                    .monospace()
                    .color(common::COLOR_ADDED),
            );
        }
        if stat.added > 0 && stat.deleted > 0 {
            ns_label(ui, egui::RichText::new(" ").size(font_size));
        }
        if stat.deleted > 0 {
            ns_label(
                ui,
                egui::RichText::new(format!("-{}", stat.deleted))
                    .size(font_size)
                    .monospace()
                    .color(common::COLOR_DELETED),
            );
        }
    }

    let file_key = (
        state.selected_file(),
        state.cached_visible_count,
        state.cached_reviewed_count,
    );
    if state.status_bar_cache.file_key != Some(file_key) {
        let file_total = state.cached_visible_count;
        let file_num = state
            .file_tree()
            .place(state.selected_file())
            .map_or(0, |place| place + 1);
        let reviewed_pct = if file_total > 0 {
            (state.cached_reviewed_count as f32 / file_total as f32 * 100.0) as u32
        } else {
            0
        };
        state.status_bar_cache.file_label =
            format!("File {file_num}/{file_total} ({reviewed_pct}% reviewed)");
        state.status_bar_cache.file_key = Some(file_key);
    }
    ns_label(ui, egui::RichText::new(" · ").color(muted).size(font_size));
    ns_label(
        ui,
        egui::RichText::new(&state.status_bar_cache.file_label)
            .size(font_size)
            .color(muted),
    );

    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let help_icon = if nf { "\u{eb32}" } else { "?" };
        let help_btn = ui.button(
            egui::RichText::new(help_icon)
                .monospace()
                .size((font_size * 1.4).round()),
        );
        if help_btn.clicked() {
            state.help_open.toggle();
        }
        help_btn.on_hover_text("Toggle help (?)");

        let is_reviewed = state.is_reviewed(state.selected_file());
        let next_label = if is_reviewed {
            "→ Next".to_string()
        } else {
            format!("{} Next", common::icon_check(nf))
        };
        let next_btn = ui.add(egui::Button::new(
            egui::RichText::new(&next_label)
                .monospace()
                .size(font_size)
                .color(muted),
        ));
        if next_btn.clicked() {
            if is_reviewed {
                state.select_next_file();
            } else {
                state.mark_reviewed_and_next();
            }
        }
        let next_kb = &state.settings.keybinds.mark_reviewed_next;
        next_btn.on_hover_ui(|ui| {
            let kb_str = next_kb.display_string(nf);
            ui.label(if is_reviewed {
                format!("Go to next file ({kb_str})")
            } else {
                format!("Mark reviewed & go to next ({kb_str})")
            });
        });

        if !state.all_loaded() {
            let (computed, total) = state.load_progress();
            ns_label(
                ui,
                egui::RichText::new(format!("Loading {computed}/{total}"))
                    .size(font_size)
                    .color(muted),
            );
            ui.add(egui::Spinner::new().size(font_size));
        } else if !state.force_computing.is_empty() {
            let n = state.force_computing.len();
            let label = if n == 1 {
                "Loading 1 file...".to_string()
            } else {
                format!("Loading {n} files...")
            };
            ns_label(ui, egui::RichText::new(label).size(font_size).color(muted));
            ui.add(egui::Spinner::new().size(font_size));
        }

        if state.cached_visible_count > 0
            && state.cached_reviewed_count == state.cached_visible_count
        {
            let check = common::icon_check(nf);
            ns_label(
                ui,
                egui::RichText::new(format!("Review complete {check}"))
                    .size(font_size)
                    .color(egui::Color32::from_rgb(0x73, 0xC9, 0x91)),
            );
        }
    });
}

/// Compute the "Hunk i/n" label for the current scroll position.
fn hunk_label(state: &AppState, vp_rows: usize) -> String {
    let Some(diff_data) = state.diff_cache.get(&state.selected_file()) else {
        return String::new();
    };
    let total_hunks = diff_data.hunks.len();
    let mode = state.diff_mode;
    let scroll_data_row = diff_data
        .fold_state
        .view_row_to_data_row(state.scroll_row(), mode);
    let total_view_rows = diff_data.fold_state.total_view_rows(mode);
    let bottom_data_row = diff_data.fold_state.view_row_to_data_row(
        (state.scroll_row() + vp_rows).min(total_view_rows.saturating_sub(1)),
        mode,
    );

    // Find the first hunk that overlaps the viewport.
    let in_viewport = diff_data
        .hunks
        .iter()
        .position(|h| h.row_range.start <= bottom_data_row && h.row_range.end > scroll_data_row)
        .map(|i| i + 1);

    let mut current_hunk = if let Some(h) = in_viewport {
        h
    } else {
        // No hunk overlaps the viewport — fall back to the last one passed.
        diff_data
            .hunks
            .iter()
            .rposition(|h| h.row_range.start <= scroll_data_row)
            .map_or(0, |i| i + 1)
    };

    // Before first hunk — show 1 to avoid confusing "0".
    if current_hunk == 0 && total_hunks > 0 {
        current_hunk = 1;
    }
    if state.scroll_row() + vp_rows >= total_view_rows && total_hunks > 0 {
        current_hunk = total_hunks;
    }
    format!("Hunk {current_hunk}/{total_hunks}")
}
