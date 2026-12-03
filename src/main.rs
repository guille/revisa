mod app;
#[cfg(feature = "dev-tools")]
mod bench;
mod domain;
mod highlight;
mod timeline;
mod ui;

use clap::{Parser, Subcommand};
use std::path::PathBuf;

/// A native GUI tool for reviewing git PR diffs.
#[derive(Parser, Debug)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Open the diff viewer for two directories.
    Diff {
        /// Path to the left (old) directory
        #[arg(long)]
        left: PathBuf,

        /// Path to the right (new) directory
        #[arg(long)]
        right: PathBuf,

        /// Path to a custom settings TOML file
        #[arg(long)]
        config: Option<PathBuf>,

        /// Re-read and compare file contents, skipping identical files.
        /// Useful when comparing arbitrary directories (not needed for git difftool).
        #[arg(long)]
        recheck: bool,

        /// (Dev only) Print the startup timeline to stderr. See BENCH.md.
        #[cfg(feature = "dev-tools")]
        #[arg(long)]
        timeline: bool,
    },
    /// Build the syntax highlighting cache.
    ///
    /// Combines the bundled syntax set with any .sublime-syntax files found in
    /// the user syntaxes directory (~/.config/revisa/syntaxes/ by default)
    /// and writes a compiled cache to ~/.cache/revisa/syntaxes.bin.
    BuildCache {
        /// Directory containing extra .sublime-syntax files.
        /// Defaults to ~/.config/revisa/syntaxes/
        #[arg(long)]
        syntaxes_dir: Option<PathBuf>,

        /// (Dev only) Rebuild the bundled syntax cache from source.
        /// Reads from assets/bundled_syntaxes/ and writes assets/bundled_syntaxes.bin.
        #[cfg(feature = "dev-tools")]
        #[arg(long)]
        bundled: bool,
    },
    /// (Dev only) Run the domain-layer benchmark suite over a generated
    /// corpus (or an external left/right pair).
    #[cfg(feature = "dev-tools")]
    Bench {
        /// Only report stages whose name contains this substring.
        #[arg(long)]
        filter: Option<String>,

        /// Benchmark an existing left directory instead of generating a corpus.
        #[arg(long, requires = "right")]
        left: Option<PathBuf>,

        /// Benchmark an existing right directory instead of generating a corpus.
        #[arg(long, requires = "left")]
        right: Option<PathBuf>,

        /// Corpus size multiplier.
        #[arg(long, default_value_t = 1)]
        scale: usize,

        /// Timed iterations per stage; the median is reported.
        #[arg(long, default_value_t = 3)]
        iterations: usize,

        /// Corpus generator seed.
        #[arg(long, default_value_t = 0x00C0_FFEE)]
        seed: u64,

        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// (Dev only) Count search dispatches vs. applies during the initial
    /// background diff load, driving the real AppState windowlessly.
    #[cfg(feature = "dev-tools")]
    Storm {
        /// Corpus size multiplier.
        #[arg(long, default_value_t = 4)]
        scale: usize,

        /// Corpus generator seed.
        #[arg(long, default_value_t = 0x00C0_FFEE)]
        seed: u64,

        /// Search query to hold during the load.
        #[arg(long, default_value = "config")]
        query: String,

        /// Compositor tick cap: no frame lands sooner than 1/fps.
        #[arg(long, default_value_t = 60.0)]
        fps: f64,

        /// Delay before opening search, emulating a user reacting to the load.
        #[arg(long, default_value_t = 0)]
        delay_ms: u64,
    },
}

fn main() {
    #[cfg(feature = "dev-tools")]
    let t0 = std::time::Instant::now();
    let cli = Cli::parse();

    match cli.command {
        Command::Diff {
            left,
            right,
            config,
            recheck,
            #[cfg(feature = "dev-tools")]
            timeline,
        } => {
            #[cfg(feature = "dev-tools")]
            if timeline {
                timeline::start(t0);
            }
            run_diff(left, right, config, recheck);
        }
        Command::BuildCache {
            syntaxes_dir,
            #[cfg(feature = "dev-tools")]
            bundled,
        } => {
            #[cfg(feature = "dev-tools")]
            if bundled {
                run_build_bundled(syntaxes_dir);
                return;
            }
            run_build_cache(syntaxes_dir);
        }
        #[cfg(feature = "dev-tools")]
        Command::Bench {
            filter,
            left,
            right,
            scale,
            iterations,
            seed,
            json,
        } => {
            bench::run(&bench::Options {
                filter,
                left,
                right,
                scale,
                iterations,
                seed,
                json,
            });
        }
        #[cfg(feature = "dev-tools")]
        Command::Storm {
            scale,
            seed,
            query,
            fps,
            delay_ms,
        } => {
            bench::storm::run(&bench::storm::Options {
                scale,
                seed,
                query,
                fps,
                delay_ms,
            });
        }
    }
}

fn run_build_cache(syntaxes_dir: Option<PathBuf>) {
    let dir = syntaxes_dir.unwrap_or_else(highlight::cache::default_syntaxes_dir);
    match highlight::cache::build_syntax_cache(&dir) {
        Ok(0) => {
            println!("Nothing to add beyond the bundled syntaxes; no cache written.");
        }
        Ok(extras) => {
            let cache_path = highlight::cache::syntax_cache_path();
            let noun = if extras == 1 { "syntax" } else { "syntaxes" };
            println!(
                "Wrote cache with {extras} custom {noun} to {}",
                cache_path.display()
            );
        }
        Err(e) => {
            eprintln!("Error building syntax cache: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(feature = "dev-tools")]
fn run_build_bundled(syntaxes_dir: Option<PathBuf>) {
    let dir = syntaxes_dir.unwrap_or_else(|| std::path::PathBuf::from("assets/bundled_syntaxes"));
    match highlight::cache::build_bundled_cache(&dir) {
        Ok(count) => {
            println!("Wrote {count} syntaxes to assets/bundled_syntaxes.bin");
        }
        Err(e) => {
            eprintln!("Error building bundled syntax cache: {e}");
            std::process::exit(1);
        }
    }
}

#[allow(clippy::needless_pass_by_value)]
fn run_diff(left: PathBuf, right: PathBuf, config: Option<PathBuf>, filter_unchanged: bool) {
    // Load settings from config file.
    let settings = match &config {
        Some(path) => domain::settings::Settings::load_from(path),
        None => domain::settings::Settings::load_default(),
    };
    let settings = match settings {
        Ok(s) => s,
        Err(e) => {
            eprintln!("Error loading settings: {e}");
            std::process::exit(1);
        }
    };

    let theme_path: Option<PathBuf> = settings.behavior.theme.clone();

    let file_pairs = match domain::file_pair::walk_and_pair(
        &left,
        &right,
        filter_unchanged,
        settings.behavior.rename_limit,
    ) {
        Ok(pairs) => pairs,
        Err(e) => {
            eprintln!("Error scanning directories: {e}");
            std::process::exit(1);
        }
    };

    if file_pairs.is_empty() {
        eprintln!("No file differences found between the two directories.");
        std::process::exit(0);
    }

    timeline::mark("walk_done");
    // Both overlap window creation; joined once the window exists.
    let fonts = {
        let face = settings.font.face.clone();
        std::thread::spawn(move || {
            let fonts = load_fonts(&face);
            timeline::mark("fonts_done");
            fonts
        })
    };
    let preload = {
        let settings = settings.clone();
        std::thread::spawn(move || app::Preload::new(file_pairs, theme_path.as_deref(), settings))
    };

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1400.0, 900.0])
            .with_title(env!("CARGO_PKG_NAME")),
        ..Default::default()
    };

    if let Err(e) = eframe::run_native(
        env!("CARGO_PKG_NAME"),
        options,
        Box::new(|cc| {
            timeline::mark("creator");
            configure_visuals(&cc.egui_ctx, &settings);
            let (fonts, font_variants) = fonts
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                .unwrap_or_else(|e| {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                });
            timeline::mark("fonts_joined");
            cc.egui_ctx.set_fonts(fonts);
            let preload = preload
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            timeline::mark("preload_joined");
            let state = app::AppState::new(preload, cc.egui_ctx.clone(), font_variants);
            let auto_diff_mode_pending = state.settings.behavior.default_diff_mode
                == domain::settings::DiffModePreference::Auto;
            Ok(Box::new(RevisaApp {
                state,
                picker: ui::quick_picker::QuickPicker::new(),
                ppi_stable_frames: 0,
                last_ppi: 0.0,
                sidebar_generation: 0,
                auto_diff_mode_pending,
                default_sidebar_pct: domain::settings::Settings::default().behavior.sidebar_width,
            }))
        }),
    ) {
        eprintln!("Error: failed to start GUI: {e}");
        std::process::exit(1);
    }
}

/// Resolves the configured face and its variants via fontconfig and reads them.
fn load_fonts(face: &str) -> Result<(eframe::egui::FontDefinitions, app::FontVariants), String> {
    use eframe::egui::{FontData, FontDefinitions, FontFamily};

    let font_data = |data: Vec<u8>, index: u32| {
        let mut font = FontData::from_owned(data);
        font.index = index;
        std::sync::Arc::new(font)
    };

    let fc = fontconfig::Fontconfig::new().expect("failed to initialize fontconfig");
    let regular = find_face(&fc, face, None)
        .or_else(|| {
            eprintln!("Warning: font '{face}' not found, falling back to 'monospace'");
            find_face(&fc, "monospace", None)
        })
        .and_then(|f| Some((std::fs::read(&f.path).ok()?, f)));
    let Some((data, regular)) = regular else {
        return Err(format!(
            "could not load font '{face}' nor a 'monospace' fallback.\n\
             Configure a font via font.face in your config file."
        ));
    };

    let mut fonts = FontDefinitions::default();
    let font_key = regular.family.clone();
    fonts
        .font_data
        .insert(font_key.clone(), font_data(data, regular.index));
    for family in [FontFamily::Monospace, FontFamily::Proportional] {
        fonts
            .families
            .entry(family)
            .or_default()
            .insert(0, font_key.clone());
    }

    let variants = [
        ("Bold", ui::common::FONT_BOLD),
        ("Italic", ui::common::FONT_ITALIC),
        ("Bold Italic", ui::common::FONT_BOLD_ITALIC),
    ];
    let mut available = [false; 3];
    for (i, (style, key)) in variants.iter().enumerate() {
        // Variable fonts keep every style in the regular face, so they resolve to it
        // and fall back to regular + synthetic italic. See: https://github.com/emilk/egui/issues/3218
        if let Some(variant) = find_face(&fc, &regular.family, Some(style))
            && (&variant.path, variant.index) != (&regular.path, regular.index)
            && let Ok(data) = std::fs::read(&variant.path)
        {
            fonts
                .font_data
                .insert(key.to_string(), font_data(data, variant.index));
            fonts
                .families
                .insert(FontFamily::Name((*key).into()), vec![key.to_string()]);
            available[i] = true;
        }
    }

    Ok((
        fonts,
        app::FontVariants {
            has_bold: available[0],
            has_italic: available[1],
            has_bold_italic: available[2],
        },
    ))
}

/// Generic fontconfig aliases, which resolve to whatever family the system configures.
const GENERIC_FAMILIES: &[&str] = &[
    "monospace",
    "mono",
    "sans-serif",
    "sans",
    "serif",
    "system-ui",
];

struct FcFace {
    family: String,
    path: PathBuf,
    index: u32,
}

/// Like `fc-match`, but `None` when fontconfig substitutes a different family
/// (it always returns its closest match, even for a misspelled name).
fn find_face(fc: &fontconfig::Fontconfig, family: &str, style: Option<&str>) -> Option<FcFace> {
    use fontconfig::{FC_FAMILY, FC_STYLE, Pattern};
    use std::ffi::CString;

    let mut pattern = Pattern::new(fc).ok()?;
    pattern
        .add_string(FC_FAMILY, &CString::new(family).ok()?)
        .ok()?;
    if let Some(style) = style {
        pattern
            .add_string(FC_STYLE, &CString::new(style).ok()?)
            .ok()?;
    }
    let matched = pattern.font_match().ok()?;
    let matched_family = matched.get_string(FC_FAMILY).ok()?;
    let generic = GENERIC_FAMILIES
        .iter()
        .any(|g| g.eq_ignore_ascii_case(family));
    if !generic && !same_family(matched_family, family) {
        return None;
    }
    Some(FcFace {
        family: matched_family.to_owned(),
        path: matched.filename().ok()?.into(),
        index: matched.face_index().map_or(0, |i| i as u32),
    })
}

/// Family names compare the way fontconfig does: ignoring case and blanks.
fn same_family(a: &str, b: &str) -> bool {
    let normalize = |s: &str| {
        s.chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    normalize(a) == normalize(b)
}

/// Configure the app's visual theme.
fn configure_visuals(ctx: &eframe::egui::Context, settings: &domain::settings::Settings) {
    use eframe::egui::{Color32, Visuals};

    let mut visuals = Visuals::dark();

    let bg = settings.colors.bg_app.to_egui();
    visuals.window_fill = bg;
    visuals.panel_fill = bg;
    visuals.extreme_bg_color = bg;
    visuals.faint_bg_color = Color32::from_rgb(0x33, 0x33, 0x33);

    ctx.set_visuals(visuals);
}

/// Minimum consecutive frames with stable `pixels_per_point` before rendering.
/// Avoids the layout shift caused by winit's Wayland backend reporting ppi=1.0
/// before the compositor provides the actual scale factor.
const PPI_STABLE_THRESHOLD: u8 = 2;

struct RevisaApp {
    state: app::AppState,
    picker: ui::quick_picker::QuickPicker,
    /// Consecutive frames where `pixels_per_point` has been stable.
    /// Rendering is deferred until this reaches a threshold, avoiding the
    /// layout shift caused by winit's Wayland backend reporting an incorrect
    /// initial scale factor.
    ppi_stable_frames: u8,
    /// Last observed native pixels-per-point (used to detect DPI changes).
    last_ppi: f32,
    /// Salt for the sidebar's id; bumped on DPI changes so egui drops its
    /// persisted width, which was computed in the old scale's points.
    sidebar_generation: u32,
    /// One-shot: `default_diff_mode = "auto"` awaits resolution on the first
    /// rendered frame (once window geometry is trustworthy).
    auto_diff_mode_pending: bool,
    /// Default sidebar width percentage (used when sidebar_width is set to 0).
    default_sidebar_pct: f32,
}

impl eframe::App for RevisaApp {
    /// Track display scale factor stabilization and invalidate panel state on changes.
    ///
    /// On Wayland, winit initializes `scale_factor` to 1.0 and updates it
    /// asynchronously once the compositor maps the window to a surface.  This
    /// means the first 1-2 frames may report an incorrect ppi, causing panels
    /// to render at the wrong viewport size and produce a visible layout shift.
    ///
    /// We track consecutive frames with a stable ppi value.  The `ui()` method
    /// skips rendering (painting only `bg_app`) until ppi has been stable for
    /// `PPI_STABLE_THRESHOLD` frames.  On ppi changes we also give the sidebar
    /// a fresh id so it re-layouts from its default size at the correct scale.
    fn raw_input_hook(
        &mut self,
        _ctx: &eframe::egui::Context,
        raw_input: &mut eframe::egui::RawInput,
    ) {
        let ppi = raw_input
            .viewports
            .get(&raw_input.viewport_id)
            .and_then(|v| v.native_pixels_per_point);
        match ppi {
            Some(ppi) if (self.last_ppi - ppi).abs() > f32::EPSILON => {
                self.last_ppi = ppi;
                self.ppi_stable_frames = 0;
                // Shaped galleys embed glyph metrics for the old scale.
                self.state.galley_cache.borrow_mut().clear();
                self.sidebar_generation = self.sidebar_generation.wrapping_add(1);
            }
            Some(_) => {
                self.ppi_stable_frames = self.ppi_stable_frames.saturating_add(1);
            }
            // Platform doesn't report native ppi (e.g. some X11 setups).
            // Skip the warmup — there's no ppi instability to handle.
            None => {
                self.ppi_stable_frames = self.ppi_stable_frames.max(PPI_STABLE_THRESHOLD);
            }
        }
    }

    fn ui(&mut self, root_ui: &mut eframe::egui::Ui, _frame: &mut eframe::Frame) {
        use eframe::egui;
        let ctx = root_ui.ctx().clone();
        timeline::mark_once("frame1");

        // On Wayland with HiDPI, winit reports ppi=1.0 for the first 1-2 frames
        // before the compositor provides the actual value.  Rendering during this
        // period produces a visible layout shift when the viewport resizes.
        if self.ppi_stable_frames < PPI_STABLE_THRESHOLD {
            ctx.request_repaint();
            let bg = self.state.settings.colors.bg_app.to_egui();
            root_ui.painter().rect_filled(root_ui.max_rect(), 0.0, bg);
            root_ui.centered_and_justified(|ui| {
                ui.add(
                    eframe::egui::Spinner::new()
                        .size(32.0)
                        .color(bg.linear_multiply(2.0)),
                );
            });
            return;
        }
        timeline::mark_once("content1");

        // Derive UI font sizes from the main font size.
        let status_bar_font_size =
            (self.state.settings.font.size * ui::common::UI_FONT_RATIO).round();
        let status_bar_height = status_bar_font_size + 13.0;
        let sidebar_max = ctx.content_rect().width() * 0.35;
        let sidebar_pct = if self.state.settings.behavior.sidebar_width > 0.0 {
            self.state.settings.behavior.sidebar_width
        } else {
            // When configured to start hidden, use the default width when toggled on.
            self.default_sidebar_pct
        };
        let sidebar_default = ctx.content_rect().width() * sidebar_pct / 100.0;

        // Resolve default_diff_mode = "auto" on the first rendered frame, once
        // window geometry is trustworthy (post ppi-stabilization).
        if self.auto_diff_mode_pending {
            self.auto_diff_mode_pending = false;
            let sidebar_w = if self.state.sidebar_visible {
                sidebar_default.clamp(ui::file_list::SIDEBAR_MIN_WIDTH, sidebar_max)
            } else {
                0.0
            };
            let diff_width = ctx.content_rect().width() - sidebar_w;
            self.state.diff_mode =
                ui::diff_view::resolve_auto_mode(&ctx, self.state.settings.font.size, diff_width);
        }

        // Drain background diff computation results.
        self.state.poll_background();
        if self.state.files_computed >= self.state.file_pairs.len() {
            timeline::mark_once("all_loaded");
        }

        // Handle global keybinds (always active).
        let mut toggle_picker = false;
        let mut toggle_sidebar = false;
        let mut toggle_help = false;
        let mut goto_line = false;
        let kb = &self.state.settings.keybinds;
        ctx.input(|input| {
            for event in &input.events {
                match event {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } => {
                        if kb.quick_picker.matches(*key, *modifiers) {
                            toggle_picker = true;
                        } else if kb.goto_line.matches(*key, *modifiers) {
                            goto_line = true;
                        } else if kb.toggle_sidebar.matches(*key, *modifiers) {
                            toggle_sidebar = true;
                        } else if *key == egui::Key::Questionmark
                            || (*key == egui::Key::F1 && modifiers.is_none())
                        {
                            toggle_help = true;
                        }
                    }
                    egui::Event::Text(text) if text == "?" => toggle_help = true,
                    _ => {}
                }
            }
        });

        // Help overlay takes priority over everything.
        if toggle_help && !self.picker.is_open() {
            self.state.help_open.toggle();
        }
        if self.state.help_open {
            // Skip overlay input on the frame it was just opened, so the same
            // keypress that toggled it on doesn't immediately close it.
            if !toggle_help {
                ui::help_overlay::show(
                    &ctx,
                    &mut self.state.help_open,
                    &self.state.settings.keybinds,
                    self.state.settings.behavior.use_nerdfont_icons,
                );
            }
        }

        // Skip interactive actions when help or picker is active.
        if !self.state.help_open {
            if toggle_picker {
                if self.picker.is_open() {
                    self.picker.cancel(&mut self.state);
                } else {
                    self.picker.open(&self.state);
                }
            }
            if goto_line && !self.picker.is_open() {
                self.picker.open_goto_line(&self.state);
            }
            if toggle_sidebar && !self.picker.is_open() {
                self.state.sidebar_visible.toggle();
            }
        }

        // If picker is open, it takes priority for input.
        let picker_active = if self.state.help_open {
            false
        } else {
            ui::quick_picker::show(&ctx, &mut self.state, &mut self.picker)
        };
        let picker_open = self.picker.is_open();

        if self.state.sidebar_visible {
            egui::Panel::left(("file_list", self.sidebar_generation))
                .default_size(sidebar_default)
                .min_size(ui::file_list::SIDEBAR_MIN_WIDTH)
                .max_size(sidebar_max)
                .show(root_ui, |ui| {
                    if self.state.search.open {
                        ui::search_panel::show(ui, &mut self.state, picker_open);
                    } else {
                        ui::file_list::show(ui, &mut self.state);
                    }
                });
        }

        // Status bar at bottom.
        let status_bar_bg = self.state.settings.colors.bg_header.to_egui();
        let border_color = self.state.settings.colors.fg_gutter_separator.to_egui();

        egui::Panel::bottom("status_bar")
            .exact_size(status_bar_height)
            .frame(
                egui::Frame::NONE
                    .fill(status_bar_bg)
                    .stroke(egui::Stroke::new(1.0, border_color))
                    .inner_margin(egui::Margin::symmetric(ui::common::PANEL_H_MARGIN_I8, 0)),
            )
            .show(root_ui, |ui| {
                ui.horizontal_centered(|ui| {
                    ui::status_bar::show(ui, &mut self.state, status_bar_font_size);
                });
            });

        let open_picker =
            if !picker_active && !self.state.help_open && !self.state.review_complete.show {
                ui::diff_view::show(root_ui, &mut self.state, picker_open)
            } else {
                ui::diff_view::show_no_input(root_ui, &mut self.state, picker_open)
            };
        if open_picker && !self.state.help_open {
            self.picker.open(&self.state);
        }

        // Review-complete modal overlay.
        if ui::review_complete::show(&ctx, &mut self.state) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::same_family;

    #[test]
    fn same_family_ignores_case_and_blanks() {
        assert!(same_family("DejaVu Sans Mono", "dejavusansmono"));
        assert!(same_family("Fira Code", "FIRA  code"));
        assert!(!same_family("Fira Code", "Fira Mono"));
    }
}
