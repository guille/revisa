use crate::app::AppState;
use crate::domain::diff::DiffStat;
use crate::domain::file_diff::Placeholder;
use crate::domain::file_pair::FileChangeKind;
use crate::domain::file_tree::{FlatDir, FlatEntryKind};
use eframe::egui;
use eframe::egui::emath::GuiRounding as _;
use std::sync::Arc;

use super::common::{
    COLOR_ADDED, COLOR_DELETED, COLOR_PERMISSION, icon_dir_collapsed, icon_dir_expanded,
    kind_symbol_colored, ns_label,
};

const DIR_COLOR: egui::Color32 = egui::Color32::from_rgb(0x8B, 0x94, 0x9E);
const INDENT_PX: f32 = 14.0;
const ACCENT_COLOR: egui::Color32 = egui::Color32::from_rgb(0x00, 0x78, 0xD4);
/// Minimum width for the sidebar panel.
pub const SIDEBAR_MIN_WIDTH: f32 = 150.0;

/// Render the file list sidebar panel.
pub fn show(ui: &mut egui::Ui, state: &mut AppState) {
    // Derive sidebar font sizes from the main font size.
    let sidebar_font_size = (state.settings.font.size * super::common::UI_FONT_RATIO).round();

    // App name + version — subtle, dimmed label.
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        ui.add_space(4.0);
        let brand_color = egui::Color32::from_rgb(0xA3, 0x84, 0x5B);
        ns_label(
            ui,
            egui::RichText::new(env!("CARGO_PKG_NAME"))
                .size(sidebar_font_size + 1.0)
                .color(brand_color),
        );
        ns_label(
            ui,
            egui::RichText::new(concat!(
                env!("CARGO_PKG_VERSION_MAJOR"),
                ".",
                env!("CARGO_PKG_VERSION_MINOR")
            ))
            .size(sidebar_font_size - 1.0)
            .color(brand_color.gamma_multiply(0.6)),
        );
    });
    ui.add_space(6.0);
    ui.separator();
    ui.add_space(4.0);

    let reviewed_count = state.cached_reviewed_count;
    let total_count = state.cached_visible_count;
    let total_added = state.cached_total_added;
    let total_deleted = state.cached_total_deleted;

    // Pre-measure widths using a single galley call for the monospace font.
    let reviewed_text = format!("{reviewed_count}/{total_count} reviewed");
    let mono_font = egui::FontId::monospace(sidebar_font_size);
    let char_width = ui
        .painter()
        .layout_no_wrap("0".to_string(), mono_font.clone(), egui::Color32::WHITE)
        .size()
        .x;
    let reviewed_width = reviewed_text.len() as f32 * char_width;

    // Build stat text: "+N −M" with char-count based width estimate.
    let added_text = if total_added > 0 {
        Some(format!("+{total_added}"))
    } else {
        None
    };
    let deleted_text = if total_deleted > 0 {
        Some(format!("−{total_deleted}"))
    } else {
        None
    };
    let stat_char_count = added_text.as_ref().map_or(0, String::len)
        + deleted_text.as_ref().map_or(0, |t| t.chars().count()) // "−" is multi-byte
        + usize::from(added_text.is_some() && deleted_text.is_some()); // space separator
    let stat_width = stat_char_count as f32 * char_width;

    let available = ui.available_width();
    let spacing = ui.spacing().item_spacing.x * 2.0;
    let show_stats = stat_char_count > 0 && (reviewed_width + stat_width + spacing) <= available;

    ui.horizontal(|ui| {
        ns_label(
            ui,
            egui::RichText::new(reviewed_text)
                .monospace()
                .size(sidebar_font_size)
                .color(egui::Color32::from_rgb(0x8B, 0x94, 0x9E)),
        );
        if show_stats {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(ref text) = deleted_text {
                    ns_label(
                        ui,
                        egui::RichText::new(text)
                            .monospace()
                            .size(sidebar_font_size)
                            .color(COLOR_DELETED),
                    );
                }
                if added_text.is_some() && deleted_text.is_some() {
                    ns_label(ui, egui::RichText::new(" ").size(sidebar_font_size));
                }
                if let Some(ref text) = added_text {
                    ns_label(
                        ui,
                        egui::RichText::new(text)
                            .monospace()
                            .size(sidebar_font_size)
                            .color(COLOR_ADDED),
                    );
                }
            });
        }
    });
    ui.add_space(4.0);

    // Progress bar.
    let bar_height = 3.0;
    let bar_width = ui.available_width();
    let (bar_rect, _) =
        ui.allocate_exact_size(egui::vec2(bar_width, bar_height), egui::Sense::hover());
    let bar_track = egui::Color32::from_rgb(0x3C, 0x3C, 0x3C);
    let bar_fill = egui::Color32::from_rgb(0x3D, 0x8A, 0x3D);
    ui.painter().rect_filled(bar_rect, 1.5, bar_track);
    if total_count > 0 {
        let fraction = reviewed_count as f32 / total_count as f32;
        let fill_rect =
            egui::Rect::from_min_size(bar_rect.min, egui::vec2(bar_width * fraction, bar_height));
        ui.painter().rect_filled(fill_rect, 1.5, bar_fill);
    }

    ui.add_space(4.0);
    ui.separator();
    ui.add_space(4.0);

    let style = RowStyle::for_font(sidebar_font_size);
    let scroll_pending = state.sidebar_scroll_to_selected;
    let action = rows(ui, state, style);
    let rows_changed = matches!(
        action,
        Some(RowAction::ToggleDir(_) | RowAction::ExcludeDir(_))
    );
    match action {
        Some(RowAction::Select(idx)) => state.select_file(idx),
        Some(RowAction::ToggleReviewed(idx)) => {
            let path = state.file_pairs[idx].relative_path.clone();
            state.review_state.toggle(&path);
            state.refresh_review_counts();
        }
        Some(RowAction::ToggleDir(path)) => state.toggle_dir(&path),
        Some(RowAction::ExcludeDir(dir)) => {
            state.exclude_dir(&dir);
        }
        None => {}
    }

    // This frame's scroll was aimed at rows that have since moved: aim again.
    state.sidebar_scroll_to_selected = scroll_pending && rows_changed;
    if state.sidebar_scroll_to_selected {
        ui.ctx().request_repaint();
    }
}

/// What a click in the file list asks for, applied once the rows are drawn.
enum RowAction {
    Select(usize),
    ToggleReviewed(usize),
    ToggleDir(Vec<usize>),
    ExcludeDir(std::path::PathBuf),
}

#[derive(Clone, Copy)]
struct RowStyle {
    /// Height a row's contents are laid out to; its slot may be taller.
    content_height: f32,
    font_size: f32,
}

impl RowStyle {
    fn for_font(font_size: f32) -> Self {
        Self {
            content_height: font_size + 7.0,
            font_size,
        }
    }
}

/// Where rows go: row `i` fills `slot(i)`, one pitch below row `i - 1`.
struct RowGrid {
    origin: egui::Pos2,
    width: f32,
    slot_height: f32,
    pitch: f32,
}

/// Space below the last row, so it doesn't bleed into the status bar.
const BOTTOM_PAD: f32 = 8.0;

impl RowGrid {
    /// The checkbox is `interact_size.y` tall, so no slot is shorter.
    fn new(
        origin: egui::Pos2,
        width: f32,
        style: RowStyle,
        spacing: &egui::style::Spacing,
    ) -> Self {
        let slot_height = style.content_height.max(spacing.interact_size.y);
        Self {
            origin,
            width,
            slot_height,
            pitch: slot_height + spacing.item_spacing.y,
        }
    }

    fn slot(&self, i: usize) -> egui::Rect {
        egui::Rect::from_min_size(
            self.origin + egui::vec2(0.0, i as f32 * self.pitch),
            egui::vec2(self.width, self.slot_height),
        )
    }

    /// The rows overlapping `view`, given relative to `origin`.
    fn visible(&self, view: egui::Rangef, len: usize) -> std::ops::Range<usize> {
        let first = ((view.min / self.pitch).floor().max(0.0) as usize).min(len);
        let end = ((view.max / self.pitch).ceil().max(0.0) as usize).clamp(first, len);
        first..end
    }

    fn content_height(&self, len: usize) -> f32 {
        self.pitch * len as f32 + BOTTOM_PAD
    }
}

/// Lay out the rows inside the scroll viewport. Only rows the viewport
/// overlaps are laid out; each sits in its grid slot whatever its contents.
fn rows(ui: &mut egui::Ui, state: &AppState, style: RowStyle) -> Option<RowAction> {
    let flat = state.file_tree().rows();
    let selected = state.selected_file();
    let scroll_to = state
        .sidebar_scroll_to_selected
        .then(|| {
            flat.iter().position(
                |e| matches!(e.kind, FlatEntryKind::File { file_idx, .. } if file_idx == selected),
            )
        })
        .flatten();

    egui::ScrollArea::vertical()
        .auto_shrink([false; 2])
        .show_viewport(ui, |ui, viewport| {
            let grid = RowGrid::new(
                ui.max_rect().left_top(),
                ui.max_rect().width(),
                style,
                ui.spacing(),
            );
            ui.set_height(grid.content_height(flat.len()));
            if let Some(i) = scroll_to {
                ui.scroll_to_rect(grid.slot(i), Some(egui::Align::Center));
            }
            let mut action = None;
            for i in grid.visible(viewport.y_range(), flat.len()) {
                let entry = &flat[i];
                let indent = entry.depth as f32 * INDENT_PX;
                let row_action = match &entry.kind {
                    FlatEntryKind::Dir(dir) => dir_row(ui, grid.slot(i), state, dir, indent),
                    FlatEntryKind::File { name, file_idx } => {
                        file_row(ui, grid.slot(i), state, *file_idx, name, indent, style)
                    }
                };
                action = row_action.or(action);
            }
            action
        })
        .inner
}

fn dir_row(
    ui: &mut egui::Ui,
    slot: egui::Rect,
    state: &AppState,
    dir: &FlatDir,
    indent: f32,
) -> Option<RowAction> {
    let nerd_font = state.settings.behavior.use_nerdfont_icons;
    let row = clickable_row(ui, slot, ("dir", &dir.dir_path), |ui| {
        ui.add_space(indent);
        let arrow = if dir.expanded {
            icon_dir_expanded(nerd_font)
        } else {
            icon_dir_collapsed(nerd_font)
        };
        let arrow = egui::RichText::new(arrow).color(DIR_COLOR);
        PaintedText::plain(text_galley(ui, arrow, egui::Align::LEFT)).add(ui);
        // Truncated in the remaining space; egui shows a tooltip when elided.
        ui.add(
            egui::Label::new(egui::RichText::new(format!("{}/", dir.name)).color(DIR_COLOR))
                .selectable(false)
                .truncate(),
        );
    });

    let mut action = row
        .clicked()
        .then(|| RowAction::ToggleDir(dir.path.clone()));
    // Skip the popup machinery for rows whose menu is closed.
    if row.secondary_clicked() || row.context_menu_opened() {
        row.context_menu(|ui| {
            ui.set_min_width(140.0);
            if ui.button(format!("Exclude {}/", dir.name)).clicked() {
                action = Some(RowAction::ExcludeDir(dir.dir_path.clone()));
            }
        });
    }
    if row.container_hovered() {
        ui.painter()
            .rect_filled(slot, 0.0, egui::Color32::from_white_alpha(5));
    }
    action
}

fn file_row(
    ui: &mut egui::Ui,
    slot: egui::Rect,
    state: &AppState,
    file_idx: usize,
    name: &str,
    indent: f32,
    style: RowStyle,
) -> Option<RowAction> {
    let mut cb_clicked = false;
    let row = clickable_row(ui, slot, ("file", file_idx), |ui| {
        cb_clicked = render_file_row_inner(ui, state, file_idx, name, indent, style);
    });

    if file_idx == state.selected_file() {
        ui.painter()
            .rect_filled(slot, 0.0, egui::Color32::from_white_alpha(10));
    } else if row.container_hovered() {
        ui.painter()
            .rect_filled(slot, 0.0, egui::Color32::from_white_alpha(5));
    }
    // The checkbox sits above the row, so it takes its own clicks.
    if cb_clicked {
        Some(RowAction::ToggleReviewed(file_idx))
    } else {
        row.clicked().then_some(RowAction::Select(file_idx))
    }
}

/// Lay out a row's contents centred in `slot`, as one click target under its
/// children. The explicit id survives rows above it changing.
fn clickable_row(
    ui: &mut egui::Ui,
    slot: egui::Rect,
    id_salt: impl egui::AsIdSalt,
    add_contents: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let builder = egui::UiBuilder::new()
        .max_rect(slot)
        .layout(egui::Layout::left_to_right(egui::Align::Center))
        .scope_id(ui.scope_id().with(id_salt))
        .sense(egui::Sense::CLICK);
    ui.scope_builder(builder, |ui| {
        // The whole slot is the click target, however little the contents fill.
        ui.set_min_size(slot.size());
        add_contents(ui);
    })
    .response
}

/// Render the inner contents of a file row in the sidebar.
///
/// Returns `true` if the review checkbox was toggled.
fn render_file_row_inner(
    ui: &mut egui::Ui,
    state: &AppState,
    file_idx: usize,
    name: &str,
    indent: f32,
    style: RowStyle,
) -> bool {
    let RowStyle {
        content_height,
        font_size,
    } = style;
    let is_selected = file_idx == state.selected_file();
    let pair = &state.file_pairs[file_idx];
    let reviewed = state.review_state.is_reviewed(&pair.relative_path);
    let stat = state.diff_stats.get(file_idx).copied().flatten();

    // Accent gutter: always reserve space, only paint for selected.
    let (_, rect) = ui.allocate_space(egui::vec2(2.0, content_height));
    if is_selected {
        ui.painter().rect_filled(rect, 0.0, ACCENT_COLOR);
    }
    ui.add_space(2.0);
    ui.add_space(indent);

    // Review checkbox.
    let mut reviewed_mut = reviewed;
    let cb_response = ui.add(egui::Checkbox::without_text(&mut reviewed_mut));
    let cb_clicked = cb_response.changed();
    if cb_response.has_focus() {
        cb_response.surrender_focus();
    }

    let is_binary = state
        .diff_cache
        .get(&file_idx)
        .is_some_and(|d| d.placeholder == Some(Placeholder::Binary));
    let summary = RowSummary::new(pair.kind, pair.mode_change().is_some(), is_binary, stat);

    let badges = [
        summary.kind.map(kind_symbol_colored),
        summary.perm.then_some(("P", COLOR_PERMISSION)),
    ];
    for (symbol, color) in badges.into_iter().flatten() {
        let text = egui::RichText::new(symbol)
            .color(color)
            .strong()
            .monospace();
        PaintedText::plain(text_galley(ui, text, egui::Align::LEFT)).add(ui);
    }

    let stats_layout = StatsLayout::new(ui, summary.stats, font_size);
    let name_width = (ui.available_width() - stats_layout.width()).max(30.0);
    let name_text = if is_selected {
        egui::RichText::new(name).strong()
    } else {
        egui::RichText::new(name)
    };
    // Truncated to leave room for the stats; egui shows a tooltip when elided.
    let name_galley = egui::WidgetText::from(name_text).into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        name_width,
        egui::FontSelection::Default,
    );
    ui.add(egui::Label::new(name_galley).selectable(false));

    // Right-aligned in the remaining space, if there is any to speak of.
    let remaining = ui.available_width();
    if !stats_layout.is_empty() && remaining > 10.0 {
        let area = ui.layout().align_size_within_rect(
            egui::vec2(remaining, content_height),
            ui.available_rect_before_wrap(),
        );
        stats_layout.paint(ui, area);
    }

    cb_clicked
}

/// What a file row says beside its name: badges before it, stats after.
#[derive(Debug, PartialEq)]
struct RowSummary {
    /// Left out when only the permissions changed.
    kind: Option<FileChangeKind>,
    perm: bool,
    stats: Stats,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stats {
    Empty,
    Binary,
    Lines(DiffStat),
}

impl RowSummary {
    fn new(
        kind: FileChangeKind,
        mode_changed: bool,
        is_binary: bool,
        stat: Option<DiffStat>,
    ) -> Self {
        let perm_only = mode_changed && stat.is_some_and(|s| s.added == 0 && s.deleted == 0);
        let stats = match stat {
            _ if is_binary => Stats::Binary,
            Some(s) if s.added > 0 || s.deleted > 0 => Stats::Lines(s),
            _ => Stats::Empty,
        };
        Self {
            kind: (!perm_only).then_some(kind),
            perm: mode_changed,
            stats,
        }
    }
}

/// Text painted without a widget behind it.
struct PaintedText {
    galley: Arc<egui::Galley>,
    pill: bool,
}

const PILL_PAD: egui::Vec2 = egui::vec2(4.0, 2.0);

impl PaintedText {
    fn plain(galley: Arc<egui::Galley>) -> Self {
        Self {
            galley,
            pill: false,
        }
    }

    /// On a rounded background, like a tag.
    fn pill(galley: Arc<egui::Galley>) -> Self {
        Self { galley, pill: true }
    }

    fn size(&self) -> egui::Vec2 {
        let pad = if self.pill {
            PILL_PAD * 2.0
        } else {
            egui::Vec2::ZERO
        };
        self.galley.size() + pad
    }

    /// Place it in `ui`'s layout, as a widget of its size would be.
    fn add(&self, ui: &mut egui::Ui) {
        let (_, rect) = ui.allocate_space(self.size());
        self.paint(ui, rect);
    }

    fn paint(&self, ui: &egui::Ui, rect: egui::Rect) {
        let mut text_rect = rect;
        if self.pill {
            let fill = egui::Color32::from_gray(0x44);
            ui.painter()
                .rect_filled(rect, egui::CornerRadius::same(3), fill);
            text_rect = rect.shrink2(PILL_PAD);
        }
        // Anchored like `Label`: aligned galleys snap their rows to pixels.
        let pos = match self.galley.job.halign {
            egui::Align::LEFT => text_rect.left_top(),
            egui::Align::Center => text_rect.center_top(),
            egui::Align::RIGHT => text_rect.right_top(),
        };
        ui.painter()
            .galley(pos, Arc::clone(&self.galley), ui.visuals().text_color());
    }
}

/// Lay out `text` as a non-wrapping `Label` would.
fn text_galley(ui: &egui::Ui, text: egui::RichText, halign: egui::Align) -> Arc<egui::Galley> {
    let text = egui::WidgetText::from(text);
    let mut job = Arc::unwrap_or_clone(text.into_layout_job(
        ui.style(),
        egui::FontSelection::Default,
        ui.text_valign(),
    ));
    job.halign = halign;
    ui.fonts_mut(|fonts| fonts.layout_job(job))
}

/// A row's stats laid out once, to size the name and then to be painted.
struct StatsLayout {
    /// Rightmost first.
    texts: [Option<PaintedText>; 2],
    spacing: f32,
}

impl StatsLayout {
    fn new(ui: &egui::Ui, stats: Stats, font_size: f32) -> Self {
        let count = |n: usize, sign, color| {
            (n > 0).then(|| {
                let text = egui::RichText::new(format!("{sign}{n}"))
                    .color(color)
                    .monospace();
                PaintedText::plain(text_galley(ui, text, egui::Align::RIGHT))
            })
        };
        let texts = match stats {
            Stats::Empty => [None, None],
            Stats::Binary => [
                Some(PaintedText::pill(ui.painter().layout_no_wrap(
                    "BIN".to_owned(),
                    egui::FontId::monospace(font_size * 0.85),
                    egui::Color32::WHITE,
                ))),
                None,
            ],
            Stats::Lines(s) => [
                count(s.deleted, '-', COLOR_DELETED),
                count(s.added, '+', COLOR_ADDED),
            ],
        };
        Self {
            texts,
            spacing: ui.spacing().item_spacing.x,
        }
    }

    fn is_empty(&self) -> bool {
        self.texts.iter().all(Option::is_none)
    }

    /// Each text with how far its right edge sits from the stats' right edge.
    fn placed(&self) -> impl Iterator<Item = (&PaintedText, f32)> {
        self.texts.iter().flatten().scan(0.0, |inset, text| {
            let at = *inset;
            *inset += text.size().x + self.spacing;
            Some((text, at))
        })
    }

    /// The stats' width, with the gap that separates them from the name.
    fn width(&self) -> f32 {
        self.placed()
            .last()
            .map_or(0.0, |(text, at)| at + text.size().x + self.spacing)
    }

    /// Paint from `area`'s right edge leftwards, spaced like widgets.
    fn paint(&self, ui: &egui::Ui, area: egui::Rect) {
        for (text, inset) in self.placed() {
            let rect = egui::Align2::RIGHT_CENTER
                .align_size_within_rect(text.size(), area.with_max_x(area.right() - inset))
                .round_ui();
            text.paint(ui, rect);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{RowGrid, RowStyle, RowSummary, Stats};
    use crate::domain::diff::DiffStat;
    use crate::domain::file_pair::FileChangeKind::{Added, Modified};
    use eframe::egui::{Rangef, pos2, style::Spacing};

    #[test]
    fn row_grid_slots_and_visible_range() {
        // Default spacing: 20px interact height, 3px between rows.
        let grid = RowGrid::new(
            pos2(10.0, 100.0),
            300.0,
            RowStyle::for_font(12.0),
            &Spacing::default(),
        );
        assert_eq!(grid.slot(1).min.y - grid.slot(0).min.y, 23.0);
        assert_eq!(grid.slot(2).min, pos2(10.0, 146.0));
        assert_eq!(grid.slot(2).height(), 20.0);
        assert_eq!(grid.content_height(10), 238.0);
        let big = RowGrid::new(
            pos2(0.0, 0.0),
            1.0,
            RowStyle::for_font(24.0),
            &Spacing::default(),
        );
        assert_eq!(
            big.slot(1).min.y,
            34.0,
            "content taller than interact height"
        );

        let rows = |min, max, len| grid.visible(Rangef::new(min, max), len);
        assert_eq!(rows(0.0, 400.0, 0), 0..0, "empty list");
        assert_eq!(rows(0.0, 400.0, 5), 0..5, "shorter than the viewport");
        assert_eq!(
            rows(30.0, 100.0, 50),
            1..5,
            "partly visible rows at both ends"
        );
        assert_eq!(
            rows(46.0, 92.0, 50),
            2..4,
            "a row starting at the bottom edge is out"
        );
        assert_eq!(rows(-50.0, 100.0, 50), 0..5, "overscroll above the top");
        assert_eq!(rows(2000.0, 2300.0, 10), 10..10, "viewport past the end");
    }

    #[test]
    fn row_summary() {
        let stat = |added, deleted| Some(DiffStat { added, deleted });
        let summary = |kind, perm, stats| RowSummary { kind, perm, stats };
        let lines = |added, deleted| Stats::Lines(DiffStat { added, deleted });
        assert_eq!(
            RowSummary::new(Modified, false, false, stat(3, 1)),
            summary(Some(Modified), false, lines(3, 1))
        );
        assert_eq!(
            RowSummary::new(Added, false, false, stat(12, 0)),
            summary(Some(Added), false, lines(12, 0))
        );
        assert_eq!(
            RowSummary::new(Modified, true, false, stat(0, 0)),
            summary(None, true, Stats::Empty),
            "permission-only change"
        );
        assert_eq!(
            RowSummary::new(Modified, true, false, stat(1, 1)),
            summary(Some(Modified), true, lines(1, 1)),
            "permission and content change"
        );
        assert_eq!(
            RowSummary::new(Modified, true, false, None),
            summary(Some(Modified), true, Stats::Empty),
            "permission change, stats not computed"
        );
        assert_eq!(
            RowSummary::new(Modified, true, true, None),
            summary(Some(Modified), true, Stats::Binary),
            "binary files have no line stats"
        );
        assert_eq!(
            RowSummary::new(Modified, false, false, None),
            summary(Some(Modified), false, Stats::Empty)
        );
    }
}
