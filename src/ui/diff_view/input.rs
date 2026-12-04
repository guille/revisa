use crate::app::AppState;
use crate::domain::fold::ResolvedRow;
use eframe::egui;

/// Scroll speed multiplier for mouse wheel.
const SCROLL_SPEED: f32 = 3.0;
/// Pixels per line unit for Line-type mouse wheel events.
const LINE_SCROLL_SPEED: f32 = 50.0;
/// Exponential friction factor for momentum scrolling.
const MOMENTUM_FRICTION: f32 = 5.0;
/// Minimum velocity threshold for momentum scrolling (pixels/second).
const MOMENTUM_MIN_VY: f32 = 10.0;
/// Fraction of `pending_wheel_y` applied per frame (exponential approach to target).
const WHEEL_DRAIN_RATE: f32 = 0.3;
/// Below this threshold, apply the remainder in one go to avoid infinite tiny steps.
const WHEEL_DRAIN_MIN: f32 = 0.5;
/// EMA speed factor for velocity tracking — higher values mean faster response.
const VELOCITY_EMA_SPEED: f32 = 15.0;
/// Maximum EMA alpha — caps how quickly velocity adapts to instantaneous changes.
const VELOCITY_EMA_MAX_ALPHA: f32 = 0.6;

pub(super) fn handle_input(ctx: &egui::Context, state: &mut AppState, total_rows: usize) {
    let line_height = state.settings.behavior.line_height;
    let kb = state.settings.keybinds;
    // copy_text can't run inside ctx.input: it needs the context lock input holds.
    let mut copy_path = None;
    ctx.input(|input| {
        // Only process scroll events if the pointer is over the diff panel area.
        let pointer_over_diff = state.diff_rect.is_some_and(|rect| {
            input
                .pointer
                .hover_pos()
                .is_some_and(|pos| rect.contains(pos))
        });

        // Read MouseWheel events directly to tell trackpad from mouse wheel:
        // - Point unit = trackpad: apply at once for zero latency, track velocity for momentum
        // - Line/Page unit = mouse wheel: accumulate for smooth draining, no momentum
        let screen_h = input.content_rect().height();

        if pointer_over_diff {
            for event in &input.events {
                if let egui::Event::MouseWheel {
                    unit,
                    delta,
                    phase,
                    modifiers,
                    ..
                } = event
                {
                    let scaled = match unit {
                        egui::MouseWheelUnit::Point => *delta,
                        egui::MouseWheelUnit::Line => LINE_SCROLL_SPEED * *delta,
                        egui::MouseWheelUnit::Page => screen_h * *delta,
                    };
                    let (dy, dx) = if modifiers.shift {
                        (0.0, scaled.x + scaled.y)
                    } else {
                        (scaled.y, scaled.x)
                    };

                    if unit == &egui::MouseWheelUnit::Point {
                        if dy != 0.0 {
                            state.scroll.y -= dy * SCROLL_SPEED;
                        }
                        if dx != 0.0 {
                            state.scroll.x =
                                (state.scroll.x - dx * SCROLL_SPEED).clamp(0.0, state.scroll.max_x);
                        }

                        match phase {
                            egui::TouchPhase::Start | egui::TouchPhase::Cancel => {
                                state.scroll.vy = 0.0;
                            }
                            egui::TouchPhase::Move => {
                                if dy != 0.0 {
                                    let dt = input.stable_dt.max(0.001);
                                    let inst_vy = -dy * SCROLL_SPEED / dt;
                                    let alpha =
                                        (dt * VELOCITY_EMA_SPEED).min(VELOCITY_EMA_MAX_ALPHA);
                                    state.scroll.vy =
                                        state.scroll.vy * (1.0 - alpha) + inst_vy * alpha;
                                }
                            }
                            egui::TouchPhase::End => {
                                // apply_momentum() takes over with the accumulated velocity.
                            }
                        }
                    } else {
                        if dy != 0.0 {
                            state.scroll.pending_wheel_y += dy * SCROLL_SPEED;
                        }
                        if dx != 0.0 {
                            state.scroll.x =
                                (state.scroll.x - dx * SCROLL_SPEED).clamp(0.0, state.scroll.max_x);
                        }
                        state.scroll.vy = 0.0;
                    }
                }
            }
        }

        let vp_rows = state.viewport_rows().unwrap_or(30);
        for event in &input.events {
            if let egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            {
                if kb.find.matches(*key, *modifiers) {
                    state.toggle_search();
                    continue;
                }

                // When search is open, reuse next_file/prev_file keybinds for
                // match navigation. Allow modifier-key bindings that don't
                // conflict with typing; suppress single-key bindings.
                if state.search.open {
                    if kb.next_file.matches(*key, *modifiers) {
                        if let Some(m) = state.search.next_match() {
                            crate::ui::search_panel::navigate_to_match(state, m);
                        }
                        continue;
                    } else if kb.prev_file.matches(*key, *modifiers)
                        && let Some(m) = state.search.prev_match()
                    {
                        crate::ui::search_panel::navigate_to_match(state, m);
                        continue;
                    }

                    if kb.toggle_diff_mode.matches(*key, *modifiers)
                        || kb.open_in_editor.matches(*key, *modifiers)
                        || kb.copy_path.matches(*key, *modifiers)
                    {
                        // Fall through to the normal keybind handling below.
                    } else {
                        continue;
                    }
                }

                if kb.next_hunk.matches(*key, *modifiers) {
                    if let Some(diff_data) = state.diff_cache.get(&state.selected_file()) {
                        let current_data_row = diff_data
                            .fold_state
                            .view_row_to_data_row(state.scroll_row(), state.diff_mode);
                        if let Some(view_row) =
                            crate::domain::hunk::next_hunk_row(&diff_data.hunks, current_data_row)
                                .and_then(|dr| {
                                    diff_data.fold_state.data_to_view_row(dr, state.diff_mode)
                                })
                        {
                            state.scroll_to_row(view_row);
                        }
                    }
                } else if kb.prev_hunk.matches(*key, *modifiers) {
                    if let Some(diff_data) = state.diff_cache.get(&state.selected_file()) {
                        let current_data_row = diff_data
                            .fold_state
                            .view_row_to_data_row(state.scroll_row(), state.diff_mode);
                        if let Some(view_row) =
                            crate::domain::hunk::prev_hunk_row(&diff_data.hunks, current_data_row)
                                .and_then(|dr| {
                                    diff_data.fold_state.data_to_view_row(dr, state.diff_mode)
                                })
                        {
                            state.scroll_to_row(view_row);
                        }
                    }
                } else if kb.toggle_diff_mode.matches(*key, *modifiers) {
                    state.toggle_diff_mode();
                } else if kb.mark_reviewed_next.matches(*key, *modifiers) {
                    state.mark_reviewed_and_next();
                } else if kb.mark_reviewed.matches(*key, *modifiers) {
                    state.toggle_reviewed(state.selected_file());
                } else if kb.next_file.matches(*key, *modifiers) {
                    state.select_next_file();
                } else if kb.prev_file.matches(*key, *modifiers) {
                    state.select_prev_file();
                } else if kb.fold_all.matches(*key, *modifiers) {
                    if let Some(diff_data) = state.diff_cache.get_mut(&state.selected_file()) {
                        diff_data.fold_state.fold_all();
                    }
                } else if kb.unfold_all.matches(*key, *modifiers) {
                    if let Some(diff_data) = state.diff_cache.get_mut(&state.selected_file()) {
                        diff_data.fold_state.unfold_all();
                    }
                } else if kb.open_in_editor.matches(*key, *modifiers) {
                    state.open_in_editor();
                } else if kb.copy_path.matches(*key, *modifiers) {
                    let path = state.file_pairs[state.selected_file()]
                        .relative_path
                        .to_string_lossy()
                        .to_string();
                    copy_path = Some(path);
                } else {
                    // Standard navigation keys (not configurable).
                    match key {
                        egui::Key::ArrowDown => {
                            state.scroll_to_row(
                                (state.scroll_row() + 1).min(total_rows.saturating_sub(1)),
                            );
                        }
                        egui::Key::ArrowUp => {
                            state.scroll_to_row(state.scroll_row().saturating_sub(1));
                        }
                        egui::Key::PageDown => {
                            state.scroll_to_row(
                                (state.scroll_row() + vp_rows).min(total_rows.saturating_sub(1)),
                            );
                        }
                        egui::Key::PageUp => {
                            state.scroll_to_row(state.scroll_row().saturating_sub(vp_rows));
                        }
                        egui::Key::Home => {
                            state.scroll_to_row(0);
                        }
                        egui::Key::End => {
                            state.scroll_to_row(total_rows.saturating_sub(1));
                        }
                        egui::Key::ArrowRight => {
                            state.scroll.x = (state.scroll.x + state.diff_view_ctx.h_scroll_step)
                                .min(state.scroll.max_x);
                        }
                        egui::Key::ArrowLeft => {
                            state.scroll.x =
                                (state.scroll.x - state.diff_view_ctx.h_scroll_step).max(0.0);
                        }
                        _ => {}
                    }
                }
            }
        }
    });
    if let Some(path) = copy_path {
        ctx.copy_text(path);
        state.copied_at = Some(std::time::Instant::now());
    }

    let fold_action = ctx.input(|input| {
        if !input.pointer.any_click() {
            return None;
        }
        let click_pos = input.pointer.interact_pos()?;
        let content_rect = state.diff_content_rect?;
        if !content_rect.contains(click_pos) {
            return None;
        }
        let relative_y = click_pos.y - content_rect.min.y + state.scroll.y % line_height;
        let view_row = state.scroll_row() + (relative_y / line_height) as usize;
        let diff_data = state.diff_cache.get(&state.selected_file())?;
        if view_row >= diff_data.fold_state.total_view_rows(state.diff_mode) {
            return None;
        }
        match diff_data
            .fold_state
            .resolve_view_row(view_row, state.diff_mode)
            .0
        {
            ResolvedRow::ExpandUp { fold_id, .. } => Some((fold_id, true)),
            ResolvedRow::ExpandDown { fold_id, .. } => Some((fold_id, false)),
            ResolvedRow::Data(_) => None,
        }
    });

    if let Some((fold_id, is_up)) = fold_action {
        // Record anchor for scroll stability.
        let anchor_view = state.scroll_row();
        let sub_pixel = state.scroll.y % line_height;
        let anchor_data = state.diff_cache.get(&state.selected_file()).and_then(|d| {
            match d
                .fold_state
                .resolve_view_row(anchor_view, state.diff_mode)
                .0
            {
                ResolvedRow::Data(idx) => Some(idx),
                _ => None,
            }
        });

        if let Some(diff_data) = state.diff_cache.get_mut(&state.selected_file()) {
            if is_up {
                diff_data.fold_state.expand_up(fold_id);
            } else {
                diff_data.fold_state.expand_down(fold_id);
            }
        }

        if let Some(new_view) = anchor_data.and_then(|data_idx| {
            state
                .diff_cache
                .get(&state.selected_file())
                .and_then(|d| d.fold_state.data_to_view_row(data_idx, state.diff_mode))
        }) {
            state.scroll.y = new_view as f32 * line_height + sub_pixel;
        }
    }

    let vp_rows = state.viewport_rows().unwrap_or(30);
    state.clamp_scroll_y(total_rows, vp_rows);
}

pub(super) fn drain_pending_wheel(ctx: &egui::Context, state: &mut AppState) {
    if state.scroll.pending_wheel_y.abs() < WHEEL_DRAIN_MIN {
        if state.scroll.pending_wheel_y != 0.0 {
            state.scroll.y -= state.scroll.pending_wheel_y;
            state.scroll.pending_wheel_y = 0.0;
        }
        return;
    }
    let applied = state.scroll.pending_wheel_y * WHEEL_DRAIN_RATE;
    state.scroll.y -= applied;
    state.scroll.pending_wheel_y -= applied;
    ctx.request_repaint();
}

pub(super) fn apply_momentum(ctx: &egui::Context, state: &mut AppState, total_rows: usize) {
    // Don't apply momentum while there are active scroll events or pending wheel drain.
    let has_scroll_input = ctx.input(|i| {
        i.events
            .iter()
            .any(|e| matches!(e, egui::Event::MouseWheel { .. }))
    });
    if has_scroll_input || state.scroll.pending_wheel_y.abs() >= WHEEL_DRAIN_MIN {
        ctx.request_repaint();
        return;
    }

    if state.scroll.vy.abs() < MOMENTUM_MIN_VY {
        state.scroll.vy = 0.0;
        return;
    }

    let dt = ctx.input(|i| i.predicted_dt);
    state.scroll.y += state.scroll.vy * dt;
    state.scroll.vy *= (-MOMENTUM_FRICTION * dt).exp();

    let vp_rows = state.viewport_rows().unwrap_or(30);
    state.clamp_scroll_y(total_rows, vp_rows);
    ctx.request_repaint();
}
