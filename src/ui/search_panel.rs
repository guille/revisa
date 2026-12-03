use crate::app::{AppState, RevealTarget};
use crate::domain::search::{Group, MatchLocation, ResultLine, ResultRow};
use eframe::egui;

use super::common::{RowGrid, UI_FONT_RATIO, icon_chevron_down, icon_chevron_right, ns_label};

/// Color for the match count label.
const MATCH_COUNT_COLOR: egui::Color32 = egui::Color32::from_rgb(0x8B, 0x94, 0x9E);
/// Color for line numbers in search results.
const LINE_NUM_COLOR: egui::Color32 = egui::Color32::from_rgb(0x68, 0x68, 0x68);
/// Color for matched text in previews.
const MATCH_TEXT_COLOR: egui::Color32 = egui::Color32::from_rgb(0xFF, 0xD7, 0x00);
/// Background color for the selected result row.
const SELECTED_BG: egui::Color32 = egui::Color32::from_rgb(0x26, 0x4F, 0x78);
/// Maximum characters to show in a preview line.
const MAX_PREVIEW_CHARS: usize = 120;

/// Render the search sidebar panel.
pub fn show(ui: &mut egui::Ui, state: &mut AppState, picker_open: bool) {
    let sidebar_font_size = (state.settings.font.size * UI_FONT_RATIO).round();
    let row_height = sidebar_font_size + 7.0;

    ui.add_space(8.0);

    // Search input + match count.
    let mut query_changed = false;
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        let response = ui.add(
            egui::TextEdit::singleline(&mut state.search.query)
                .desired_width(ui.available_width() - 60.0)
                .hint_text("Search...")
                .font(egui::FontId::monospace(sidebar_font_size)),
        );

        // Auto-focus when search panel is first opened.
        if state.search.needs_focus {
            response.request_focus();
            state.search.needs_focus = false;
        }

        // Escape closes search. Re-request focus if Enter surrendered it,
        // but not if the picker just opened (it should steal focus).
        if (response.has_focus() || response.lost_focus()) && !picker_open {
            let escape_pressed = ui.input(|i| {
                i.events.iter().any(|e| {
                    matches!(
                        e,
                        egui::Event::Key {
                            key: egui::Key::Escape,
                            pressed: true,
                            ..
                        }
                    )
                })
            });

            if escape_pressed {
                state.close_search();
                return;
            }

            // Singleline TextEdit surrenders focus on Enter; reclaim it
            // so the user can keep typing.
            if response.lost_focus() {
                response.request_focus();
            }
        }

        if response.changed() {
            query_changed = true;
        }

        // Match count.
        let current = state.search.current_index().map_or(0, |i| i + 1);
        let total = state.search.total_matches();
        ns_label(
            ui,
            egui::RichText::new(format!("{current}/{total}"))
                .size(sidebar_font_size - 1.0)
                .color(MATCH_COUNT_COLOR),
        );
    });

    // Start debounce timer if query changed.
    if query_changed {
        state.search.mark_query_changed();
    }

    ui.add_space(4.0);
    ui.separator();
    ui.add_space(4.0);

    if state.search.query.is_empty() {
        ns_label(
            ui,
            egui::RichText::new("Type to search across all files")
                .size(sidebar_font_size)
                .color(MATCH_COUNT_COLOR),
        );
        return;
    }
    if !state.search.has_matches() {
        let all_files_loaded = state.files_computed >= state.file_pairs.len();
        let msg = if state.search.is_searching() || !all_files_loaded {
            "Searching\u{2026}"
        } else {
            "No results found"
        };
        ns_label(
            ui,
            egui::RichText::new(msg)
                .size(sidebar_font_size)
                .color(MATCH_COUNT_COLOR),
        );
        return;
    }

    let reveal = state.search.take_reveal();
    let current = state.search.current_index();
    let style = RowStyle {
        font_size: sidebar_font_size,
        nerd_font: state.settings.behavior.use_nerdfont_icons,
    };
    let rows = state.search.rows();
    let action = egui::ScrollArea::vertical()
        .auto_shrink([false; 2])
        .show_viewport(ui, |ui, viewport| {
            let grid = RowGrid::in_ui(ui, row_height);
            let len = rows.len();
            ui.set_height(grid.content_height(len));
            if let Some(row) = reveal.and_then(|idx| rows.row_of(idx)) {
                ui.scroll_to_rect(grid.slot(row), Some(egui::Align::Center));
            }
            let mut action = None;
            for (i, row) in rows.in_range(grid.visible(viewport.y_range(), len)) {
                let slot = grid.slot(i);
                let row_action = match row {
                    ResultRow::Header { group, collapsed } => {
                        header_row(ui, slot, state, &group, collapsed, style)
                    }
                    ResultRow::Match { index, line } => {
                        match_row(ui, slot, index, line, current == Some(index), style)
                    }
                };
                action = row_action.or(action);
            }
            action
        })
        .inner;

    let jump_to = match action {
        Some(RowAction::Toggle { file, jump_to }) => {
            state.search.toggle_group(file);
            jump_to
        }
        Some(RowAction::Select(idx)) => Some(idx),
        None => None,
    };
    if let Some(m) = jump_to.and_then(|idx| state.search.select(idx)) {
        navigate_to_match(state, m);
    }
}

/// What a click in the results asks for, applied once the rows are drawn.
enum RowAction {
    /// Collapse or expand `file`'s group, jumping to `jump_to` if given.
    Toggle { file: usize, jump_to: Option<usize> },
    /// Focus the match with this global index.
    Select(usize),
}

#[derive(Clone, Copy)]
struct RowStyle {
    font_size: f32,
    nerd_font: bool,
}

fn header_row(
    ui: &egui::Ui,
    slot: egui::Rect,
    state: &AppState,
    group: &Group,
    collapsed: bool,
    style: RowStyle,
) -> Option<RowAction> {
    let file = group.file_index();
    let response = ui.interact(
        slot,
        ui.scope_id().with(("header", file)),
        egui::Sense::click(),
    );
    let painter = ui.painter();

    if response.hovered() {
        painter.rect_filled(slot, 0.0, egui::Color32::from_white_alpha(8));
    }
    let file_color = if file == state.selected_file() {
        egui::Color32::WHITE
    } else {
        egui::Color32::from_rgb(0xCC, 0xCC, 0xCC)
    };

    // Collapse/expand arrow.
    let arrow = if collapsed {
        icon_chevron_right(style.nerd_font)
    } else {
        icon_chevron_down(style.nerd_font)
    };
    let arrow_galley = painter.layout_no_wrap(
        arrow.to_string(),
        egui::FontId::monospace(style.font_size - 1.0),
        MATCH_COUNT_COLOR,
    );
    painter.galley(
        egui::pos2(
            slot.min.x + 4.0,
            slot.center().y - arrow_galley.size().y / 2.0,
        ),
        arrow_galley,
        MATCH_COUNT_COLOR,
    );

    // File name.
    let name_galley = painter.layout_no_wrap(
        state.file_pairs[file]
            .relative_path
            .to_string_lossy()
            .into_owned(),
        egui::FontId::monospace(style.font_size),
        file_color,
    );
    painter.galley(
        egui::pos2(
            slot.min.x + 18.0,
            slot.center().y - name_galley.size().y / 2.0,
        ),
        name_galley,
        file_color,
    );

    // Match count (right-aligned).
    let count_galley = painter.layout_no_wrap(
        group.len().to_string(),
        egui::FontId::monospace(style.font_size - 1.0),
        MATCH_COUNT_COLOR,
    );
    painter.galley(
        egui::pos2(
            slot.max.x - count_galley.size().x - 8.0,
            slot.center().y - count_galley.size().y / 2.0,
        ),
        count_galley,
        MATCH_COUNT_COLOR,
    );

    // Clicking an expanded group's header also jumps to its first match.
    response.clicked().then(|| RowAction::Toggle {
        file,
        jump_to: (!collapsed).then(|| group.first_index()),
    })
}

fn match_row(
    ui: &egui::Ui,
    slot: egui::Rect,
    index: usize,
    line: Option<ResultLine>,
    is_current: bool,
    style: RowStyle,
) -> Option<RowAction> {
    let response = ui.interact(
        slot,
        ui.scope_id().with(("match", index)),
        egui::Sense::click(),
    );
    let painter = ui.painter();

    if is_current {
        painter.rect_filled(slot, 0.0, SELECTED_BG);
    } else if response.hovered() {
        painter.rect_filled(slot, 0.0, egui::Color32::from_rgb(0x2A, 0x2D, 0x2E));
    }

    if let Some(row) = line {
        // Line number.
        let num_galley = painter.layout_no_wrap(
            format!("{:>5}", row.line_num),
            egui::FontId::monospace(style.font_size - 1.0),
            LINE_NUM_COLOR,
        );
        painter.galley(
            egui::pos2(
                slot.min.x + 8.0,
                slot.center().y - num_galley.size().y / 2.0,
            ),
            num_galley,
            LINE_NUM_COLOR,
        );

        // Line content with match highlighted.
        let trimmed_start = row.text.len() - row.text.trim_start().len();
        let display_byte_end =
            trimmed_start + byte_offset_of_nth_char(&row.text[trimmed_start..], MAX_PREVIEW_CHARS);
        let match_start = row.range.start.clamp(trimmed_start, display_byte_end);
        let match_end = row.range.end.clamp(trimmed_start, display_byte_end);

        let default_format = egui::TextFormat {
            font_id: egui::FontId::monospace(style.font_size - 1.0),
            color: egui::Color32::from_rgb(0xCC, 0xCC, 0xCC),
            ..Default::default()
        };
        let highlight_format = egui::TextFormat {
            color: MATCH_TEXT_COLOR,
            ..default_format.clone()
        };

        let mut job = egui::text::LayoutJob::default();
        if match_start > trimmed_start {
            job.append(
                &row.text[trimmed_start..match_start],
                0.0,
                default_format.clone(),
            );
        }
        if match_end > match_start {
            job.append(&row.text[match_start..match_end], 0.0, highlight_format);
        }
        if match_end < display_byte_end {
            job.append(&row.text[match_end..display_byte_end], 0.0, default_format);
        }
        painter.galley(
            egui::pos2(slot.min.x + 52.0, slot.center().y - style.font_size / 2.0),
            painter.layout_job(job),
            egui::Color32::PLACEHOLDER,
        );
    }

    response.clicked().then_some(RowAction::Select(index))
}

/// Navigate to a search match: switch file if needed, unfold, scroll.
pub fn navigate_to_match(state: &mut AppState, m: MatchLocation) {
    if m.file_index != state.selected_file() {
        state.select_file(m.file_index);
    }

    let idx = state.selected_file();
    if !state.diff_cache.contains_key(&idx) {
        // Compute on a background thread rather than freezing the UI thread;
        // the reveal finishes when it lands.
        state.dispatch_force_compute(idx);
    }
    state.reveal(idx, RevealTarget::DataRow(m.data_row));
}

/// Get the byte offset of the nth char in a string.
fn byte_offset_of_nth_char(s: &str, n: usize) -> usize {
    s.char_indices()
        .nth(n)
        .map_or(s.len(), |(byte_idx, _)| byte_idx)
}
