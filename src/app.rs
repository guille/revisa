use crate::domain::diff::DiffStat;
use crate::domain::file_diff::{
    FileDiffData, PairDiff, failed_diff_data, file_diff_data, read_and_diff,
};
use crate::domain::file_pair::FilePair;
use crate::domain::file_tree::FileTree;
use crate::domain::fold::DiffMode;
use crate::domain::load_queue::LoadQueue;
use crate::domain::review_state::ReviewState;
use crate::domain::search::SearchResults;
use crate::highlight::Highlighter;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// File 0 is built before the first frame only up to this many lines a side.
const FIRST_FILE_SYNC_LINES: usize = 4_000;

/// Font variant availability, populated by `load_fonts` at startup.
#[derive(Clone, Copy)]
pub struct FontVariants {
    pub has_bold: bool,
    pub has_italic: bool,
    pub has_bold_italic: bool,
}

/// Scroll position and momentum state for the diff view.
#[derive(Default)]
pub struct ScrollState {
    /// Vertical scroll offset in pixels (sub-pixel for smooth scrolling).
    pub y: f32,
    /// Vertical scroll velocity in pixels/second (for momentum scrolling).
    pub vy: f32,
    /// If set, the diff view should center this view-row in the viewport on the next frame.
    pub pending_center_row: Option<usize>,
    /// Horizontal scroll offset in pixels.
    pub x: f32,
    /// Maximum allowed horizontal scroll (based on visible line widths).
    pub max_x: f32,
    /// True while the user is dragging the horizontal scrollbar thumb.
    pub h_scrollbar_drag: bool,
    /// Accumulated mouse wheel delta waiting to be drained (for smooth scrolling).
    pub pending_wheel_y: f32,
    /// A row to unfold and center once its file's diff is available.
    pending_reveal: Option<(usize, RevealTarget)>,
}

/// A row to bring into view with [`AppState::reveal`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevealTarget {
    /// A 1-based new-side line number, clamped to the last row.
    Line(usize),
    /// An index into the file's aligned rows.
    DataRow(usize),
}

/// State for the "review complete" popup notification.
#[derive(Default)]
pub struct ReviewCompletePopup {
    /// Whether the popup should be shown.
    pub show: bool,
    /// Set when user dismisses the popup; prevents re-trigger until count drops below total.
    pub dismissed: bool,
    /// Whether the popup was open on the previous frame (for input gating).
    pub was_open: bool,
}

/// Results handed back from background workers to the UI thread.
enum BgMsg {
    /// A file's diff from the initial background load.
    Loaded(usize, FileDiffData),
    /// A "Calculate anyway" diff, plus the stat phase 1 may have skipped.
    Forced(usize, FileDiffData, Option<DiffStat>),
    /// Whole-corpus search results for the query they were computed for.
    Search(String, SearchResults),
}

/// Runs one file's background work, turning a panic into `None` so one bad file
/// can't stall the rest or take down the app. Needs unwinding (no `panic = "abort"`).
fn recover<T>(job: impl FnOnce() -> T) -> Option<T> {
    // Jobs share only immutable state, so nothing is left half-updated.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).ok()
}

/// What the background load workers share.
struct Loader {
    queue: Arc<Mutex<LoadQueue<PairDiff>>>,
    pairs: Vec<FilePair>,
    highlighter: Arc<Highlighter>,
    settings: crate::domain::settings::Settings,
    bg: BgSender,
}

impl Loader {
    /// Build queued files until none are left.
    fn run(&self) {
        loop {
            let next = lock_queue(&self.queue).next();
            let Some((i, read)) = next else {
                return;
            };
            let data =
                recover(|| file_diff_data(&self.pairs[i], read, &self.highlighter, &self.settings))
                    .unwrap_or_else(|| failed_diff_data(&self.settings));
            self.bg.send(BgMsg::Loaded(i, data));
            // Lets a search or force-compute dispatched during the load run between files.
            rayon::yield_now();
        }
    }
}

fn lock_queue(queue: &Mutex<LoadQueue<PairDiff>>) -> MutexGuard<'_, LoadQueue<PairDiff>> {
    // Never held across a build, so a panicking build can't poison it.
    queue.lock().expect("load queue lock")
}

/// Sending half of the background channel; every send also wakes the UI.
#[derive(Clone)]
struct BgSender {
    tx: Sender<BgMsg>,
    ctx: Option<eframe::egui::Context>,
}

impl BgSender {
    fn send(&self, msg: BgMsg) {
        // Load completions get a deadline so a burst shares one repaint instead of
        // driving the frame loop at full rate just for the progress text.
        let delay = match msg {
            BgMsg::Loaded(..) => Duration::from_millis(100),
            BgMsg::Forced(..) | BgMsg::Search(..) => Duration::ZERO,
        };
        if self.tx.send(msg).is_ok()
            && let Some(ctx) = &self.ctx
        {
            ctx.request_repaint_after(delay);
        }
    }
}

/// Top-level application state shared between all UI panels.
pub struct AppState {
    pub file_pairs: Vec<FilePair>,
    /// Private so every change goes through a method that refreshes the counts.
    review_state: ReviewState,
    /// Index into `file_pairs` of the currently selected file. Private so every
    /// switch goes through a method that keeps the search highlights in sync.
    selected_file: usize,
    /// Scroll position and momentum.
    pub scroll: ScrollState,
    /// Cached diff data per file (by index into file_pairs).
    pub diff_cache: HashMap<usize, FileDiffData>,
    /// Shared highlighter (loaded once).
    pub highlighter: Arc<Highlighter>,
    /// Whether the sidebar is visible.
    pub sidebar_visible: bool,
    /// Whether the help overlay is visible.
    pub help_open: bool,
    /// Per-file diff statistics (eagerly computed at startup).
    pub diff_stats: Vec<Option<DiffStat>>,
    /// The sidebar's tree, the per-file exclusions and the rows they produce.
    tree: FileTree,
    /// Set to true when selected_file changes; consumed by sidebar to scroll into view.
    pub sidebar_scroll_to_selected: bool,
    /// Rect of the diff view area (set after panel layout, used for scroll hit-testing).
    pub diff_rect: Option<eframe::egui::Rect>,
    /// Part of `diff_rect` below the file header, where rows are drawn.
    pub diff_content_rect: Option<eframe::egui::Rect>,
    /// Instrumentation: full-corpus searches handed to the pool.
    #[cfg(feature = "dev-tools")]
    pub search_dispatches: u32,
    /// Instrumentation: search results actually applied to the UI state. The gap
    /// against `search_dispatches` is whole-corpus work computed and then discarded.
    #[cfg(feature = "dev-tools")]
    pub search_applies: u32,
    /// Background work hands its results back through this channel.
    bg_tx: BgSender,
    bg_rx: Receiver<BgMsg>,
    /// Files still to be built in the background, shared with the load workers.
    load_queue: Arc<Mutex<LoadQueue<PairDiff>>>,
    /// Application settings (loaded from config file).
    pub settings: crate::domain::settings::Settings,
    /// Cached diff view rendering context (derived from settings, computed once).
    pub diff_view_ctx: crate::ui::diff_view::DiffViewCtx,
    /// Cross-frame cache of shaped line galleys; invalidated per file on diff
    /// recompute and wholesale on display-scale changes.
    pub galley_cache: std::cell::RefCell<crate::ui::diff_view::GalleyCache>,
    /// Header display strings for the selected file; rebuilt on selection change.
    pub header_cache: crate::ui::diff_view::HeaderCache,
    /// Status-bar labels; rebuilt on scroll/selection/fold transitions.
    pub status_bar_cache: crate::ui::status_bar::StatusBarCache,
    /// Editor command resolved once at startup:
    /// `behavior.editor`, then `$VISUAL`, then `$EDITOR`.
    pub editor_cmd: Option<String>,
    /// Timestamp when the path was last copied to clipboard (for feedback indicator).
    pub copied_at: Option<std::time::Instant>,
    /// Cached visible file count (invalidated on exclusion change).
    pub cached_visible_count: usize,
    /// Cached number of reviewed files (excluding excluded dirs).
    pub cached_reviewed_count: usize,
    /// Cached total lines added across all files.
    pub cached_total_added: usize,
    /// Cached total lines deleted across all files.
    pub cached_total_deleted: usize,
    /// Current diff display mode (side-by-side or unified).
    pub diff_mode: crate::domain::fold::DiffMode,
    /// Review-complete popup state.
    pub review_complete: ReviewCompletePopup,
    /// Search state for Ctrl+F find-in-diff.
    pub search: crate::domain::search::SearchState,
    /// File indices currently being force-computed (prevents duplicate spawns).
    pub force_computing: HashSet<usize>,
}

/// Startup work that needs no window, so it can overlap window creation:
/// highlighter load, phase 1, and the files built up front.
pub struct Preload {
    file_pairs: Vec<FilePair>,
    settings: crate::domain::settings::Settings,
    highlighter: Arc<Highlighter>,
    diff_stats: Vec<Option<DiffStat>>,
    diff_cache: HashMap<usize, FileDiffData>,
    /// Read and diffed but not built; left to the background pool.
    pending: Vec<Option<PairDiff>>,
}

impl Preload {
    pub fn new(
        file_pairs: Vec<FilePair>,
        theme_path: Option<&Path>,
        settings: crate::domain::settings::Settings,
    ) -> Self {
        let highlighter = Arc::new(Highlighter::new(theme_path));

        // Phase 1: read all files and compute diffs in parallel.
        let max_lines = settings.behavior.max_diff_lines;
        let phase1: Vec<PairDiff> = file_pairs
            .par_iter()
            .map(|p| read_and_diff(p, max_lines))
            .collect();
        crate::timeline::mark("phase1_done");

        let diff_stats: Vec<Option<DiffStat>> = phase1.iter().map(|p| p.stat).collect();

        // Phase 2: build placeholders and a small file 0 now; the background
        // pool computes the rest.
        let mut diff_cache = HashMap::new();
        let mut pending: Vec<Option<PairDiff>> = phase1.into_iter().map(Some).collect();
        for (i, slot) in pending.iter_mut().enumerate() {
            let build_now = slot.as_ref().is_some_and(|read| {
                read.is_placeholder()
                    || (i == 0
                        && read.old_lines.len().max(read.new_lines.len()) <= FIRST_FILE_SYNC_LINES)
            });
            if build_now {
                let read = slot.take().expect("phase 1 populated every entry");
                diff_cache.insert(
                    i,
                    file_diff_data(&file_pairs[i], read, &highlighter, &settings),
                );
            }
        }

        crate::timeline::mark("preload_done");
        Self {
            file_pairs,
            settings,
            highlighter,
            diff_stats,
            diff_cache,
            pending,
        }
    }
}

impl AppState {
    /// Shared constructor logic for `new` and `new_for_test`.
    #[allow(clippy::too_many_arguments)]
    fn build(
        file_pairs: Vec<FilePair>,
        highlighter: Arc<Highlighter>,
        settings: crate::domain::settings::Settings,
        diff_view_ctx: crate::ui::diff_view::DiffViewCtx,
        diff_cache: HashMap<usize, FileDiffData>,
        diff_stats: Vec<Option<DiffStat>>,
        (bg_tx, bg_rx): (BgSender, Receiver<BgMsg>),
        pending: Vec<Option<PairDiff>>,
    ) -> Self {
        let total_added: usize = diff_stats.iter().flatten().map(|s| s.added).sum();
        let total_deleted: usize = diff_stats.iter().flatten().map(|s| s.deleted).sum();
        let tree = FileTree::new(file_pairs.iter().map(|fp| fp.relative_path.as_path()));
        crate::timeline::order(tree.files());
        let selected_file = 0;
        let load_queue = LoadQueue::new(pending, tree.display_order(), selected_file);
        let file_pairs_len = file_pairs.len();
        Self {
            review_state: ReviewState::new(file_pairs_len),
            file_pairs,
            selected_file,
            scroll: ScrollState {
                max_x: f32::MAX,
                ..Default::default()
            },
            diff_cache,
            sidebar_visible: settings.behavior.sidebar_width > 0.0,
            help_open: false,
            diff_stats,
            tree,
            sidebar_scroll_to_selected: true,
            diff_rect: None,
            diff_content_rect: None,
            #[cfg(feature = "dev-tools")]
            search_dispatches: 0,
            #[cfg(feature = "dev-tools")]
            search_applies: 0,
            bg_tx,
            bg_rx,
            load_queue: Arc::new(Mutex::new(load_queue)),
            diff_view_ctx,
            galley_cache: std::cell::RefCell::new(crate::ui::diff_view::GalleyCache::default()),
            header_cache: crate::ui::diff_view::HeaderCache::default(),
            status_bar_cache: crate::ui::status_bar::StatusBarCache::default(),
            editor_cmd: settings
                .behavior
                .editor
                .clone()
                .or_else(|| std::env::var("VISUAL").ok())
                .or_else(|| std::env::var("EDITOR").ok()),
            copied_at: None,
            cached_visible_count: file_pairs_len,
            cached_reviewed_count: 0,
            cached_total_added: total_added,
            cached_total_deleted: total_deleted,
            diff_mode: match settings.behavior.default_diff_mode {
                crate::domain::settings::DiffModePreference::Unified => DiffMode::Unified,
                // Auto starts side-by-side provisionally; resolved before first render.
                _ => DiffMode::SideBySide,
            },
            review_complete: ReviewCompletePopup::default(),
            highlighter,
            settings,
            search: crate::domain::search::SearchState::default(),
            force_computing: HashSet::new(),
        }
    }

    pub fn new(preload: Preload, ctx: eframe::egui::Context, font_variants: FontVariants) -> Self {
        let Preload {
            file_pairs,
            settings,
            highlighter,
            diff_stats,
            diff_cache,
            pending,
        } = preload;

        let (tx, bg_rx) = std::sync::mpsc::channel();
        let bg_tx = BgSender { tx, ctx: Some(ctx) };

        let diff_view_ctx =
            crate::ui::diff_view::DiffViewCtx::from_settings(&settings, font_variants);

        let state = Self::build(
            file_pairs,
            highlighter,
            settings,
            diff_view_ctx,
            diff_cache,
            diff_stats,
            (bg_tx, bg_rx),
            pending,
        );
        state.spawn_loaders();
        state
    }

    /// Start a load worker on every pool thread.
    fn spawn_loaders(&self) {
        if self.load_queue().is_empty() {
            return;
        }
        let loader = self.loader();
        rayon::spawn_broadcast(move |_| loader.run());
    }

    fn loader(&self) -> Loader {
        Loader {
            queue: Arc::clone(&self.load_queue),
            pairs: self.file_pairs.clone(),
            highlighter: Arc::clone(&self.highlighter),
            settings: self.settings.clone(),
            bg: self.bg_tx.clone(),
        }
    }

    fn load_queue(&self) -> MutexGuard<'_, LoadQueue<PairDiff>> {
        lock_queue(&self.load_queue)
    }

    /// Whether the initial background load is over.
    pub fn all_loaded(&self) -> bool {
        self.load_queue().outstanding() == 0
    }

    /// Files done with (built, or dropped by an exclusion) out of all files.
    pub fn load_progress(&self) -> (usize, usize) {
        let total = self.file_pairs.len();
        (total - self.load_queue().outstanding(), total)
    }

    /// Dispatch a force-compute for a file that exceeded the size limit.
    /// Re-reads from disk and computes the full diff on a background thread.
    pub fn dispatch_force_compute(&mut self, idx: usize) {
        if self.force_computing.contains(&idx) || idx >= self.file_pairs.len() {
            return;
        }
        self.force_computing.insert(idx);

        let pair = self.file_pairs[idx].clone();
        let hl = Arc::clone(&self.highlighter);
        let settings = self.settings.clone();
        let bg = self.bg_tx.clone();

        rayon::spawn(move || {
            let (data, stat) = recover(|| {
                // Unlimited: force-compute exists to diff files over the limit.
                let read = read_and_diff(&pair, 0);
                let stat = read.stat;
                (file_diff_data(&pair, read, &hl, &settings), stat)
            })
            .unwrap_or_else(|| (failed_diff_data(&settings), None));
            bg.send(BgMsg::Forced(idx, data, stat));
        });
    }

    /// Drain completed background work into the UI state.
    pub fn poll_background(&mut self) {
        let mut had_new = false;
        let mut stats_backfilled = false;
        // Single-flight dispatch means at most one; applied after the drain so it
        // sees every diff that landed this frame.
        let mut search_result = None;
        while let Ok(msg) = self.bg_rx.try_recv() {
            match msg {
                BgMsg::Loaded(idx, data) => {
                    crate::timeline::landed(idx);
                    had_new = true;
                    self.load_queue().landed(idx);
                    // Don't cache results for excluded files.
                    if !self.is_file_excluded(idx) {
                        // Never rendered before, so it has no galleys to invalidate.
                        self.diff_cache.insert(idx, data);
                    }
                }
                BgMsg::Forced(idx, data, stat) => {
                    had_new = true;
                    self.force_computing.remove(&idx);
                    // The file may have been excluded while it was computing.
                    if !self.is_file_excluded(idx) {
                        self.diff_cache.insert(idx, data);
                        self.galley_cache.borrow_mut().invalidate_file(idx);
                    }
                    // Backfill the stat phase 1 skipped for over-limit files.
                    if stat.is_some() && self.diff_stats.get(idx).is_some_and(Option::is_none) {
                        self.diff_stats[idx] = stat;
                        stats_backfilled = true;
                    }
                }
                BgMsg::Search(query, file_results) => search_result = Some((query, file_results)),
            }
        }
        if stats_backfilled {
            self.refresh_review_counts();
        }

        // Applied before the dispatch check so that a landing result can hand straight
        // off to a pending dispatch within the same frame — nothing else guarantees
        // another repaint to come back for.
        if let Some((query, file_results)) = search_result {
            #[cfg(feature = "dev-tools")]
            {
                self.search_applies += 1;
            }
            let tree = &self.tree;
            self.search
                .apply_background_results(&query, file_results, |f| tree.is_excluded(f));
        }

        // Newly arrived diffs are not covered by the current results.
        if had_new && self.search.open && !self.search.query.is_empty() {
            self.search.mark_corpus_grown();
        }

        if let Some(deadline) = self.search.pending_dispatch_at {
            let now = std::time::Instant::now();
            if now < deadline {
                if let Some(ctx) = &self.bg_tx.ctx {
                    ctx.request_repaint_after(deadline - now);
                }
            } else {
                self.search.pending_dispatch_at = None;
                if self.search.query.is_empty() {
                    self.search.clear_results();
                } else {
                    // Re-arms itself if a search is still in flight.
                    self.dispatch_background_search();
                }
            }
        }
    }

    /// Dispatch a search to the background thread pool.
    ///
    /// Only one search runs at a time: overlapping passes would each do whole-corpus
    /// work only for all but the last to be discarded, and the last to finish could
    /// have snapshotted fewer files. If a search is already
    /// in flight this arms the pending deadline instead, and the collect step in
    /// `poll_background` picks it up as soon as the in-flight one lands.
    pub fn dispatch_background_search(&mut self) {
        use crate::domain::search::{FileMatches, SearchableFileData};

        if self.search.searching {
            self.search.pending_dispatch_at = Some(std::time::Instant::now());
            return;
        }

        #[cfg(feature = "dev-tools")]
        {
            self.search_dispatches += 1;
        }

        let query = self.search.query.clone();
        self.search.searching = true;

        // Snapshot only the data needed for searching (lightweight, no styled spans).
        let file_data: Vec<(usize, SearchableFileData)> = self
            .diff_cache
            .iter()
            .filter(|&(&idx, _)| !self.is_file_excluded(idx))
            .map(|(&idx, data)| (idx, SearchableFileData::from_diff_data(data)))
            .collect();

        let bg = self.bg_tx.clone();

        rayon::spawn(move || {
            let files = file_data
                .into_par_iter()
                .filter_map(|(idx, data)| recover(|| FileMatches::search(idx, data, &query)))
                .collect();
            bg.send(BgMsg::Search(query, SearchResults::new(files)));
        });
    }

    /// Create state for testing (no background thread, no egui context needed).
    #[cfg(test)]
    pub fn new_for_test(file_pairs: Vec<FilePair>) -> Self {
        Self::new_for_test_loading(file_pairs, |_| true)
    }

    /// Like `new_for_test`, but files not `built_now` are left queued, with no workers.
    #[cfg(test)]
    fn new_for_test_loading(file_pairs: Vec<FilePair>, built_now: impl Fn(usize) -> bool) -> Self {
        let highlighter = Arc::new(Highlighter::new(None));
        let defaults = crate::domain::settings::Settings::default();
        let phase1: Vec<PairDiff> = file_pairs
            .iter()
            .map(|p| read_and_diff(p, defaults.behavior.max_diff_lines))
            .collect();
        let diff_stats: Vec<Option<DiffStat>> = phase1.iter().map(|p| p.stat).collect();
        let mut diff_cache = HashMap::new();
        let mut pending = Vec::new();
        for (i, read) in phase1.into_iter().enumerate() {
            if built_now(i) {
                let data = file_diff_data(&file_pairs[i], read, &highlighter, &defaults);
                diff_cache.insert(i, data);
                pending.push(None);
            } else {
                pending.push(Some(read));
            }
        }
        let (tx, bg_rx) = std::sync::mpsc::channel();
        let diff_view_ctx = crate::ui::diff_view::DiffViewCtx::from_settings(
            &defaults,
            FontVariants {
                has_bold: false,
                has_italic: false,
                has_bold_italic: false,
            },
        );
        Self::build(
            file_pairs,
            highlighter,
            defaults,
            diff_view_ctx,
            diff_cache,
            diff_stats,
            (BgSender { tx, ctx: None }, bg_rx),
            pending,
        )
    }

    /// Get the currently selected file pair. Panics in debug builds if out of bounds.
    pub fn selected_pair(&self) -> &FilePair {
        debug_assert!(
            self.selected_file < self.file_pairs.len(),
            "selected_file {} out of bounds (len {})",
            self.selected_file,
            self.file_pairs.len(),
        );
        &self.file_pairs[self.selected_file]
    }

    pub fn is_reviewed(&self, file: usize) -> bool {
        self.review_state.is_reviewed(file)
    }

    pub fn toggle_reviewed(&mut self, file: usize) {
        self.review_state.toggle(file);
        self.refresh_review_counts();
    }

    /// Recompute cached review/visible counts. Call after review state or exclusion changes.
    fn refresh_review_counts(&mut self) {
        self.cached_visible_count = self.tree.files().count();
        self.cached_reviewed_count = self
            .tree
            .files()
            .filter(|&i| self.review_state.is_reviewed(i))
            .count();
        // Recompute aggregate diff stats for visible (non-excluded) files.
        let mut added = 0usize;
        let mut deleted = 0usize;
        for (i, stat) in self.diff_stats.iter().enumerate() {
            if let Some(stat) = stat
                && !self.is_file_excluded(i)
            {
                added += stat.added;
                deleted += stat.deleted;
            }
        }
        self.cached_total_added = added;
        self.cached_total_deleted = deleted;

        let all_reviewed = self.cached_visible_count > 0
            && self.cached_reviewed_count == self.cached_visible_count;
        if all_reviewed && !self.review_complete.dismissed {
            self.review_complete.show = true;
        }
        if !all_reviewed {
            self.review_complete.dismissed = false;
        }
    }

    /// Open the currently selected file in `editor_cmd` (resolved at startup).
    /// Only opens the new (right) file — opening deleted files is not useful.
    pub fn open_in_editor(&self) {
        let pair = self.selected_pair();
        let Some(file_path) = pair.right_path.as_ref() else {
            // Deleted file — nothing useful to open.
            return;
        };

        // Resolve symlinks so the editor opens the real file.
        let resolved = std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.clone());

        let Some(cmd) = self.editor_cmd.as_deref() else {
            eprintln!(
                "No editor configured. Set behavior.editor in config.toml, or $VISUAL / $EDITOR."
            );
            return;
        };

        let line = self.editor_target_line().unwrap_or(1);
        let argv = crate::domain::editor::build_argv(cmd, &resolved, line);
        if argv.is_empty() {
            return;
        }

        match std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .spawn()
        {
            Ok(_) => {}
            Err(e) => eprintln!("Failed to open editor '{cmd}': {e}"),
        }
    }

    /// New-side line number to open the editor at: the vertical middle of the
    /// on-screen rows, since editors center the line they are given.
    /// None when the diff isn't available yet or the file has no new-side lines.
    fn editor_target_line(&self) -> Option<usize> {
        let diff_data = self.diff_cache.get(&self.selected_file)?;
        let total_view_rows = diff_data.fold_state.total_view_rows(self.diff_mode);
        let line_at = |view_row| {
            diff_data.data_row_to_line(
                diff_data
                    .fold_state
                    .view_row_to_data_row(view_row, self.diff_mode),
            )
        };

        // Middle of the visible *rows*, not of the viewport: a view shorter than
        // the viewport (short file, or most of it folded away) leaves slack below
        // the last row, and aiming at the viewport's center overshoots into it.
        let top = self.scroll_row().min(total_view_rows.saturating_sub(1));
        let bottom = (top + self.viewport_rows().unwrap_or(0)).min(total_view_rows);
        let middle = usize::midpoint(top, bottom);
        // Past the last new-side line (a file ending in deletions) — the top row
        // is the best remaining anchor.
        line_at(middle).or_else(|| line_at(top))
    }

    pub fn file_tree(&self) -> &FileTree {
        &self.tree
    }

    /// Collapse or expand the directory at `path` (child indices from the root).
    pub fn toggle_dir(&mut self, path: &[usize]) {
        self.tree.toggle_dir(path);
    }

    pub fn selected_file(&self) -> usize {
        self.selected_file
    }

    /// Select a file from the top, scrolling the sidebar to it.
    pub fn select_file(&mut self, idx: usize) {
        if idx < self.file_pairs.len() {
            self.show_file_at(idx, 0.0, 0.0);
            self.sidebar_scroll_to_selected = true;
        }
    }

    /// Show a file at the given scroll position.
    pub fn show_file_at(&mut self, idx: usize, scroll_y: f32, scroll_x: f32) {
        if idx < self.file_pairs.len() {
            self.selected_file = idx;
            self.load_queue().prioritize(idx);
            self.scroll.y = scroll_y;
            self.scroll.vy = 0.0;
            self.scroll.x = scroll_x;
        }
    }

    /// Unfold and center `target` in `file` (the selected file), now if its
    /// diff is available or else once it lands.
    pub fn reveal(&mut self, file: usize, target: RevealTarget) {
        self.scroll.pending_reveal = Some((file, target));
        self.apply_pending_reveal();
    }

    /// Finish a pending [`Self::reveal`] once its diff is available. Dropped if
    /// the user moved to another file meanwhile. Cheap no-op when nothing is pending.
    pub fn apply_pending_reveal(&mut self) {
        let Some((file, target)) = self.scroll.pending_reveal else {
            return;
        };
        if file != self.selected_file {
            self.scroll.pending_reveal = None;
            return;
        }
        let Some(diff_data) = self.diff_cache.get_mut(&file) else {
            return;
        };
        self.scroll.pending_reveal = None;
        let data_row = match target {
            RevealTarget::Line(line) => diff_data
                .line_to_data_row(line)
                .or_else(|| diff_data.aligned_rows.len().checked_sub(1)),
            RevealTarget::DataRow(row) => Some(row),
        };
        let Some(data_row) = data_row else {
            return;
        };
        diff_data.fold_state.expose_data_row(data_row);
        if let Some(view_row) = diff_data
            .fold_state
            .data_to_view_row(data_row, self.diff_mode)
        {
            self.scroll.pending_center_row = Some(view_row);
        }
    }

    /// Open the search sidebar, showing the sidebar if it was hidden.
    pub fn open_search(&mut self) {
        self.search.open = true;
        self.search.needs_focus = true;
        self.search.sidebar_was_hidden = !self.sidebar_visible;
        self.sidebar_visible = true;
        if !self.search.query.is_empty() {
            self.dispatch_background_search();
        }
    }

    /// Close the search sidebar, hiding the sidebar again if search opened it.
    pub fn close_search(&mut self) {
        self.search.open = false;
        if self.search.sidebar_was_hidden {
            self.sidebar_visible = false;
            self.search.sidebar_was_hidden = false;
        }
    }

    pub fn toggle_search(&mut self) {
        if self.search.open {
            self.close_search();
        } else {
            self.open_search();
        }
    }

    /// Current top visible row index (derived from scroll_y).
    pub fn scroll_row(&self) -> usize {
        (self.scroll.y / self.settings.behavior.line_height) as usize
    }

    /// Number of fully visible rows below the diff header.
    /// None before the first panel layout, when `diff_content_rect` is still unset.
    pub fn viewport_rows(&self) -> Option<usize> {
        self.diff_content_rect.map(|r| {
            (r.height() / self.settings.behavior.line_height)
                .floor()
                .max(1.0) as usize
        })
    }

    /// Set scroll to a specific row (snapping to row boundary, cancels momentum).
    pub fn scroll_to_row(&mut self, row: usize) {
        self.scroll.y = row as f32 * self.settings.behavior.line_height;
        self.scroll.vy = 0.0;
    }

    /// Toggle between SideBySide and Unified diff modes, preserving scroll position.
    pub fn toggle_diff_mode(&mut self) {
        let old_mode = self.diff_mode;
        let new_mode = match old_mode {
            crate::domain::fold::DiffMode::SideBySide => crate::domain::fold::DiffMode::Unified,
            crate::domain::fold::DiffMode::Unified => crate::domain::fold::DiffMode::SideBySide,
        };
        let scroll_row = self.scroll_row();
        self.diff_mode = new_mode;
        // Scroll preservation needs the diff data; skip it while the file is
        // still computing (mode toggle is global, so it still applies).
        if let Some(diff_data) = self.diff_cache.get(&self.selected_file) {
            let data_row = diff_data
                .fold_state
                .view_row_to_data_row(scroll_row, old_mode);
            let new_view_row = diff_data
                .fold_state
                .data_to_view_row(data_row, new_mode)
                .unwrap_or(0);
            self.scroll.y = new_view_row as f32 * self.settings.behavior.line_height;
        }
        self.scroll.vy = 0.0;
        self.scroll.pending_wheel_y = 0.0;
    }

    /// Clamp scroll_y to valid range for current file.
    /// `viewport_rows` is the number of fully visible rows in the viewport.
    pub fn clamp_scroll_y(&mut self, total_rows: usize, viewport_rows: usize) {
        let last_start_row = total_rows.saturating_sub(viewport_rows);
        let max_y = last_start_row as f32 * self.settings.behavior.line_height;
        self.scroll.y = self.scroll.y.clamp(0.0, max_y);

        if self.scroll.y <= 0.0 || self.scroll.y >= max_y {
            self.scroll.vy = 0.0;
        }
    }

    /// Mark current file as reviewed and select next unreviewed file.
    /// With nothing left to advance to, re-surface the review-complete popup.
    pub fn mark_reviewed_and_next(&mut self) {
        self.review_state.mark_reviewed(self.selected_file);
        let next = self
            .tree
            .files_after(self.selected_file)
            .find(|&i| !self.review_state.is_reviewed(i));
        if next.is_none() {
            self.review_complete.dismissed = false;
        }
        self.refresh_review_counts();
        if let Some(next) = next {
            self.select_file(next);
        }
    }

    /// Select the file one row down in the sidebar, wrapping around.
    pub fn select_next_file(&mut self) {
        let next = self.tree.files_after(self.selected_file).next();
        if let Some(next) = next {
            self.select_file(next);
        }
    }

    /// Select the file one row up in the sidebar, wrapping around.
    pub fn select_prev_file(&mut self) {
        let prev = self.tree.files_before(self.selected_file).next();
        if let Some(prev) = prev {
            self.select_file(prev);
        }
    }

    /// Check if a file is excluded via directory exclusion. O(1) lookup.
    pub fn is_file_excluded(&self, idx: usize) -> bool {
        self.tree.is_excluded(idx)
    }

    /// Exclude a directory (hides all files under it, frees their diff cache).
    /// Returns `false` if excluding would hide all files (operation rejected).
    pub fn exclude_dir(&mut self, dir: &std::path::Path) -> bool {
        // Check that at least one file would remain visible.
        let would_remain = self.file_pairs.iter().enumerate().any(|(i, _)| {
            !self.is_file_excluded(i) && !self.file_pairs[i].relative_path.starts_with(dir)
        });
        if !would_remain {
            return false;
        }
        let under_dir = self.file_pairs.iter().enumerate();
        let under_dir = under_dir.filter(|(_, fp)| fp.relative_path.starts_with(dir));
        let newly = self.tree.exclude(under_dir.map(|(i, _)| i));
        self.load_queue().skip(newly.iter().copied());
        for i in newly {
            self.diff_cache.remove(&i);
        }
        self.search.forget_files(|f| self.tree.is_excluded(f));
        // If currently selected file is now excluded, select next visible.
        if self.is_file_excluded(self.selected_file) {
            self.select_next_file();
        }
        self.refresh_review_counts();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_diff::test_support::{make_diff_data, make_diff_data_with_hunks};
    use crate::domain::file_diff::{LineIndex, Placeholder};
    use crate::domain::file_pair::FileChangeKind;
    use crate::domain::hunk::{AlignedRow, Hunk};
    use crate::highlight::StyledRows;
    use std::path::PathBuf;

    // ── editor_target_line ───────────────────────────────────────────

    /// A viewport `rows` tall, in the row units `scroll_row` uses.
    fn set_viewport_rows(state: &mut AppState, rows: usize) {
        let height = rows as f32 * state.settings.behavior.line_height;
        state.diff_content_rect = Some(eframe::egui::Rect::from_min_size(
            eframe::egui::pos2(0.0, 0.0),
            eframe::egui::vec2(800.0, height),
        ));
    }

    #[test]
    fn editor_target_line_without_viewport_uses_top_row() {
        let mut state = make_state(&["a.rs"]);
        state.diff_cache.insert(
            0,
            make_diff_data(vec![
                AlignedRow::Both {
                    left_line: 0,
                    right_line: 0,
                    modified: false,
                },
                AlignedRow::LeftOnly { left_line: 1 },
                AlignedRow::RightOnly { right_line: 1 },
            ]),
        );
        assert_eq!(state.editor_target_line(), Some(1));
        state.scroll_to_row(2);
        assert_eq!(state.editor_target_line(), Some(2));
        // Viewport top is a deleted line — scans forward to the next new-side line.
        state.scroll_to_row(1);
        assert_eq!(state.editor_target_line(), Some(2));
    }

    #[test]
    fn editor_target_line_aims_at_viewport_middle() {
        let mut state = make_state(&["a.rs"]);
        let rows: Vec<AlignedRow> = (0..100)
            .map(|i| AlignedRow::Both {
                left_line: i,
                right_line: i,
                modified: true,
            })
            .collect();
        state.diff_cache.insert(0, make_diff_data(rows));
        set_viewport_rows(&mut state, 20);

        // Rows 0..20 visible → row 10 → line 11.
        assert_eq!(state.editor_target_line(), Some(11));
        state.scroll_to_row(30);
        assert_eq!(state.editor_target_line(), Some(41));
    }

    #[test]
    fn editor_target_line_ignores_viewport_slack_below_short_file() {
        let mut state = make_state(&["a.rs"]);
        let rows: Vec<AlignedRow> = (0..5)
            .map(|i| AlignedRow::RightOnly { right_line: i })
            .collect();
        state.diff_cache.insert(0, make_diff_data(rows));
        // Viewport much taller than the file: aim at the middle of the 5 rows,
        // not at the viewport's center (which would clamp to the last line).
        set_viewport_rows(&mut state, 40);
        assert_eq!(state.editor_target_line(), Some(3));
    }

    #[test]
    fn editor_target_line_ignores_viewport_slack_at_end_of_file() {
        let mut state = make_state(&["a.rs"]);
        let rows: Vec<AlignedRow> = (0..30)
            .map(|i| AlignedRow::RightOnly { right_line: i })
            .collect();
        state.diff_cache.insert(0, make_diff_data(rows));
        set_viewport_rows(&mut state, 20);
        // Scrolled past the last full screenful: rows 20..30 are on screen, so
        // the middle is row 25, not row 29.
        state.scroll_to_row(20);
        assert_eq!(state.editor_target_line(), Some(26));
    }

    #[test]
    fn editor_target_line_targets_hunk_when_folds_shrink_the_view() {
        let mut state = make_state(&["a.rs"]);
        // A long file whose only change sits in the middle: everything else
        // folds away, leaving a view far shorter than the viewport.
        let rows: Vec<AlignedRow> = (0..90)
            .map(|i| AlignedRow::Both {
                left_line: i,
                right_line: i,
                modified: (44..46).contains(&i),
            })
            .collect();
        state.diff_cache.insert(
            0,
            make_diff_data_with_hunks(rows, vec![Hunk { row_range: 44..46 }]),
        );
        set_viewport_rows(&mut state, 40);
        // Visible: leading fold, context lines 42..44, the change on 45..46,
        // context 47..49, trailing fold. The middle lands on the change.
        assert_eq!(state.editor_target_line(), Some(46));
    }

    #[test]
    fn editor_target_line_falls_back_when_middle_has_no_new_side() {
        let mut state = make_state(&["a.rs"]);
        let mut rows = vec![AlignedRow::Both {
            left_line: 0,
            right_line: 0,
            modified: false,
        }];
        // File ends in a long run of deletions: the middle row has no new-side
        // line at or after it, so the top row's line is used.
        rows.extend((1..40).map(|i| AlignedRow::LeftOnly { left_line: i }));
        state.diff_cache.insert(0, make_diff_data(rows));
        set_viewport_rows(&mut state, 20);
        assert_eq!(state.editor_target_line(), Some(1));
    }

    #[test]
    fn editor_target_line_none_without_diff_data() {
        let state = make_state(&["a.rs"]);
        assert_eq!(state.editor_target_line(), None);
    }

    fn make_pairs(names: &[&str]) -> Vec<FilePair> {
        names
            .iter()
            .map(|n| FilePair {
                relative_path: PathBuf::from(n),
                old_relative_path: None,
                kind: FileChangeKind::Modified,
                left_path: None,
                right_path: None,
                left_mode: None,
                right_mode: None,
            })
            .collect()
    }

    fn make_state(names: &[&str]) -> AppState {
        AppState::new_for_test(make_pairs(names))
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn select_file_resets_scroll() {
        let mut s = make_state(&["a.rs", "b.rs", "c.rs"]);
        s.scroll.y = 42.0 * 20.0;
        s.scroll.x = 100.0;
        s.select_file(2);
        assert_eq!(s.selected_file, 2);
        assert_eq!(s.scroll.y, 0.0);
        assert_eq!(s.scroll.x, 0.0);
    }

    #[test]
    fn exclude_dir_forgets_search_matches() {
        let mut s = make_state(&["src/a.rs", "b.rs"]);
        s.search.query = "x".into();
        s.search
            .apply_background_results("x", search_results(&[0, 1]), |_| false);
        s.exclude_dir(Path::new("src"));
        assert_eq!(s.search.total_matches(), 1);
        assert_eq!(s.search.current().map(|m| m.file_index), Some(1));
    }

    #[test]
    fn search_landing_after_an_exclusion_skips_excluded_files() {
        let mut s = make_state(&["src/a.rs", "b.rs"]);
        s.search.query = "x".into();
        s.exclude_dir(Path::new("src"));
        s.bg_tx
            .send(BgMsg::Search("x".into(), search_results(&[0, 1])));
        s.poll_background();
        assert_eq!(s.search.total_matches(), 1);
        assert_eq!(s.search.current().map(|m| m.file_index), Some(1));
    }

    #[test]
    fn closing_search_restores_sidebar_visibility() {
        let mut s = make_state(&["a.rs"]);
        s.sidebar_visible = false;
        s.toggle_search();
        assert!(s.search.open && s.sidebar_visible);
        s.toggle_search();
        assert!(!s.search.open && !s.sidebar_visible);

        s.sidebar_visible = true;
        s.open_search();
        s.close_search();
        assert!(s.sidebar_visible);
    }

    fn context_rows(n: usize) -> Vec<AlignedRow> {
        (0..n)
            .map(|i| AlignedRow::Both {
                left_line: i,
                right_line: i,
                modified: false,
            })
            .collect()
    }

    #[test]
    fn reveal_centers_a_loaded_row() {
        let mut s = make_state(&["a.rs"]);
        s.diff_cache.insert(0, make_diff_data(context_rows(5)));
        s.reveal(0, RevealTarget::DataRow(3));
        assert_eq!(s.scroll.pending_center_row, Some(3));
        assert_eq!(s.scroll.pending_reveal, None);
    }

    #[test]
    fn pending_reveal_is_dropped_when_the_file_changes() {
        let mut s = make_state(&["a.rs", "b.rs"]);
        s.diff_cache.remove(&0);
        s.reveal(0, RevealTarget::Line(3));
        assert!(s.scroll.pending_reveal.is_some());

        // Moving to another file before the diff lands drops the reveal, so it
        // can't apply to whichever file loads next.
        s.select_file(1);
        s.apply_pending_reveal();
        s.diff_cache.insert(0, make_diff_data(context_rows(5)));
        s.select_file(0);
        s.apply_pending_reveal();
        assert_eq!(s.scroll.pending_center_row, None);
    }

    #[test]
    fn select_file_out_of_bounds_is_noop() {
        let mut s = make_state(&["a.rs"]);
        s.select_file(99);
        assert_eq!(s.selected_file, 0);
    }

    #[test]
    fn select_next_wraps() {
        let mut s = make_state(&["a.rs", "b.rs", "c.rs"]);
        s.select_file(2);
        s.select_next_file();
        assert_eq!(s.selected_file, 0);
    }

    #[test]
    fn select_prev_wraps() {
        let mut s = make_state(&["a.rs", "b.rs", "c.rs"]);
        // selected_file starts at 0
        s.select_prev_file();
        assert_eq!(s.selected_file, 2);
    }

    #[test]
    fn select_next_empty_is_noop() {
        let mut s = make_state(&[]);
        s.select_next_file(); // should not panic
        assert_eq!(s.selected_file, 0);
    }

    #[test]
    fn select_prev_empty_is_noop() {
        let mut s = make_state(&[]);
        s.select_prev_file(); // should not panic
        assert_eq!(s.selected_file, 0);
    }

    #[test]
    fn mark_reviewed_and_next_advances() {
        let mut s = make_state(&["a.rs", "b.rs", "c.rs"]);
        // Mark a.rs reviewed, should advance to b.rs
        s.mark_reviewed_and_next();
        assert!(s.is_reviewed(0));
        assert_eq!(s.selected_file, 1);
    }

    #[test]
    fn mark_reviewed_and_next_follows_the_sidebar() {
        // src/a.rs is a rename from src/z.rs: its index sits after src/m.rs,
        // its row before it.
        let mut s = make_state(&["b.rs", "src/m.rs", "src/a.rs"]);
        s.mark_reviewed_and_next();
        assert_eq!(s.selected_file, 2, "b.rs → src/a.rs, one row down");
        s.mark_reviewed_and_next();
        assert_eq!(s.selected_file, 1);
    }

    #[test]
    fn mark_reviewed_and_next_skips_reviewed_and_excluded_files_and_wraps() {
        let mut s = make_state(&["a.rs", "b.rs", "src/c.rs", "z.rs"]);
        assert!(s.exclude_dir(Path::new("src")));
        s.toggle_reviewed(3);
        s.select_file(1);
        s.mark_reviewed_and_next();
        assert_eq!(s.selected_file, 0);
        s.mark_reviewed_and_next();
        assert_eq!(s.selected_file, 0, "nothing left to advance to");
        assert!(s.review_complete.show);
    }

    #[test]
    fn review_counts_leave_out_excluded_files() {
        let mut s = make_state(&["src/a.rs", "src/b.rs", "tests/c.rs"]);
        s.toggle_reviewed(0);
        s.toggle_reviewed(2);
        assert_eq!((s.cached_reviewed_count, s.cached_visible_count), (2, 3));
        assert!(s.exclude_dir(Path::new("src")));
        assert_eq!((s.cached_reviewed_count, s.cached_visible_count), (1, 1));
        s.toggle_reviewed(2);
        assert_eq!((s.cached_reviewed_count, s.cached_visible_count), (0, 1));
    }

    #[test]
    fn mark_reviewed_and_next_all_reviewed() {
        let mut s = make_state(&["a.rs", "b.rs"]);
        s.toggle_reviewed(0);
        s.toggle_reviewed(1);
        // All reviewed — should stay on current file
        let before = s.selected_file;
        s.mark_reviewed_and_next();
        assert_eq!(s.selected_file, before);
    }

    #[test]
    fn mark_reviewed_and_next_retriggers_dismissed_popup() {
        let mut s = make_state(&["a.rs", "b.rs"]);
        s.toggle_reviewed(0);
        s.toggle_reviewed(1);
        // Popup dismissed via "Go back".
        s.review_complete.show = false;
        s.review_complete.dismissed = true;

        s.mark_reviewed_and_next();
        assert!(s.review_complete.show);
        assert!(!s.review_complete.dismissed);
    }

    #[test]
    fn mark_reviewed_and_next_keeps_popup_closed_while_files_remain() {
        let mut s = make_state(&["a.rs", "b.rs"]);
        s.mark_reviewed_and_next();
        assert_eq!(s.selected_file, 1);
        assert!(!s.review_complete.show);
    }

    #[test]
    fn is_file_excluded_matches_prefix() {
        let mut s = make_state(&["src/a.rs", "src/b.rs", "tests/c.rs"]);
        assert!(s.exclude_dir(Path::new("src")));
        assert!(s.is_file_excluded(0));
        assert!(s.is_file_excluded(1));
        assert!(!s.is_file_excluded(2));
    }

    #[test]
    fn select_next_skips_excluded() {
        let mut s = make_state(&["a.rs", "src/b.rs", "c.rs"]);
        assert!(s.exclude_dir(Path::new("src")));
        // Start at a.rs (idx 0), next should skip src/b.rs (idx 1) -> c.rs (idx 2)
        s.select_next_file();
        assert_eq!(s.selected_file, 2);
    }

    #[test]
    fn select_prev_skips_excluded() {
        let mut s = make_state(&["a.rs", "src/b.rs", "c.rs"]);
        assert!(s.exclude_dir(Path::new("src")));
        s.select_file(2);
        // prev from c.rs should skip src/b.rs -> a.rs
        s.select_prev_file();
        assert_eq!(s.selected_file, 0);
    }

    #[test]
    fn select_next_and_prev_follow_the_sidebar() {
        // src/a.rs is a rename from src/z.rs, so it sits after src/m.rs.
        let mut s = make_state(&["b.rs", "src/m.rs", "src/a.rs"]);
        // The status bar's "File N/M" counts the same way.
        let shown = |s: &AppState| s.tree.place(s.selected_file);
        assert_eq!(shown(&s), Some(0));
        s.select_next_file();
        assert_eq!((s.selected_file, shown(&s)), (2, Some(1)));
        s.select_next_file();
        assert_eq!((s.selected_file, shown(&s)), (1, Some(2)));
        s.select_next_file();
        assert_eq!(s.selected_file, 0, "wraps to the top");
        s.select_prev_file();
        assert_eq!(s.selected_file, 1, "wraps to the bottom");
    }

    #[test]
    #[allow(clippy::float_cmp)]
    fn select_next_and_prev_leave_a_lone_visible_file_alone() {
        let mut s = make_state(&["a.rs", "src/b.rs"]);
        assert!(s.exclude_dir(Path::new("src")));
        s.scroll.y = 40.0;
        s.select_next_file();
        s.select_prev_file();
        assert_eq!(s.selected_file, 0);
        assert_eq!(s.scroll.y, 40.0, "no reselect, so no scroll reset");
    }

    #[test]
    fn select_next_wraps_skipping_excluded() {
        let mut s = make_state(&["a.rs", "src/b.rs"]);
        assert!(s.exclude_dir(Path::new("src")));
        // Next from a.rs should wrap back to a.rs (only non-excluded file)
        s.select_next_file();
        assert_eq!(s.selected_file, 0);
    }

    #[test]
    fn exclude_dir_selects_next_visible() {
        let mut s = make_state(&["src/a.rs", "tests/b.rs"]);
        // Selected is idx 0 (src/a.rs)
        assert_eq!(s.selected_file, 0);
        s.exclude_dir(Path::new("src"));
        // Should auto-select tests/b.rs (idx 1)
        assert_eq!(s.selected_file, 1);
    }

    #[test]
    fn exclude_dir_evicts_diff_cache() {
        let mut s = make_state(&["src/a.rs", "b.rs"]);
        // Fake a cache entry
        s.diff_cache.insert(
            0,
            crate::app::FileDiffData {
                old_lines: Arc::new(LineIndex::empty()),
                new_lines: Arc::new(LineIndex::empty()),
                aligned_rows: Arc::new(vec![]),
                hunks: vec![],
                left_styled: StyledRows::default(),
                right_styled: StyledRows::default(),
                styles: vec![],
                placeholder: None,
                fold_state: crate::domain::fold::FoldState::new(&[], &[], 3, 5, 20),
            },
        );
        assert!(s.diff_cache.contains_key(&0));
        s.exclude_dir(Path::new("src"));
        assert!(!s.diff_cache.contains_key(&0));
    }

    #[test]
    fn exclude_dir_rejects_if_all_would_be_excluded() {
        let mut s = make_state(&["src/a.rs", "src/b.rs"]);
        // Excluding "src" would hide everything — should be rejected.
        assert!(!s.exclude_dir(Path::new("src")));
        assert!(!s.is_file_excluded(0) && !s.is_file_excluded(1));
    }

    #[test]
    fn exclude_dir_rejects_when_already_partially_excluded() {
        let mut s = make_state(&["src/a.rs", "tests/b.rs", "lib/c.rs"]);
        assert!(s.exclude_dir(Path::new("src")));
        assert!(s.exclude_dir(Path::new("tests")));
        // Excluding "lib" would hide the last visible file — should be rejected.
        assert!(!s.exclude_dir(Path::new("lib")));
        assert!(!s.is_file_excluded(2));
    }

    /// `Preload::new` builds placeholders for oversized and binary files up
    /// front, reading the line counts carried on `PairDiff`.
    #[test]
    fn new_builds_placeholders_for_large_and_binary_files() {
        use crate::domain::file_pair::walk_and_pair;

        let dir = tempfile::tempdir().expect("tempdir");
        let (left, right) = (dir.path().join("left"), dir.path().join("right"));
        std::fs::create_dir_all(&left).expect("create left");
        std::fs::create_dir_all(&right).expect("create right");
        let write = |root: &Path, name: &str, bytes: &[u8]| {
            std::fs::write(root.join(name), bytes).expect("write fixture");
        };

        // Names chosen so the small file sorts first: the other two then land
        // past index 0, which is built eagerly regardless.
        write(&left, "a_small.txt", b"one\ntwo\nthree\n");
        write(&right, "a_small.txt", b"one\nTWO\nthree\n");
        let big_old = "old line\n".repeat(20);
        let big_new = "new line\n".repeat(20);
        write(&left, "b_large.txt", big_old.as_bytes());
        write(&right, "b_large.txt", big_new.as_bytes());
        write(&left, "c_binary.bin", b"\x00\x01\x02payload\x00");
        write(&right, "c_binary.bin", b"\x00\x01\x03payload\x00");

        // Rename detection is irrelevant here (every file exists on both
        // sides), so pin the limit rather than shelling out to git config.
        let pairs = walk_and_pair(
            &left,
            &right,
            false,
            crate::domain::settings::RenameLimit::Fixed(0),
        )
        .expect("walk");
        let index_of = |name: &str| {
            pairs
                .iter()
                .position(|p| p.relative_path == Path::new(name))
                .unwrap_or_else(|| panic!("{name} missing from pairs"))
        };
        let (small, large, binary) = (
            index_of("a_small.txt"),
            index_of("b_large.txt"),
            index_of("c_binary.bin"),
        );
        assert_eq!(small, 0, "small file must sort first for this test to bite");

        let defaults = crate::domain::settings::Settings::default();
        let settings = crate::domain::settings::Settings {
            behavior: crate::domain::settings::BehaviorSettings {
                max_diff_lines: 10,
                ..defaults.behavior
            },
            ..defaults
        };
        let state = AppState::new(
            Preload::new(pairs, None, settings),
            eframe::egui::Context::default(),
            FontVariants {
                has_bold: false,
                has_italic: false,
                has_bold_italic: false,
            },
        );

        // Under the limit and computed eagerly — a real diff, not a placeholder.
        let small_data = &state.diff_cache[&small];
        assert_eq!(small_data.placeholder, None);
        assert!(!small_data.aligned_rows.is_empty());

        // 20 lines a side against a limit of 10. The counts in the message come
        // from `PairDiff`, so a wrong count here means the wrong field was read.
        let Some(Placeholder::TooLarge(msg)) = &state.diff_cache[&large].placeholder else {
            panic!("oversized file should get a too-large placeholder");
        };
        assert!(msg.contains("20 / 20"), "unexpected message: {msg}");
        assert!(msg.contains("limit 10"), "unexpected message: {msg}");
        assert!(state.diff_cache[&large].aligned_rows.is_empty());

        // Binary is checked before size, and yields a different placeholder.
        assert_eq!(
            state.diff_cache[&binary].placeholder,
            Some(Placeholder::Binary)
        );
        // Binary content isn't line-diffed, so it contributes no line counts.
        assert!(state.diff_stats[binary].is_none());
    }

    /// File 0 is built up front only when small; a larger one is
    /// left to the background pool and arrives through `poll_background`.
    #[test]
    fn new_builds_file_zero_eagerly_only_when_small() {
        use crate::domain::file_pair::walk_and_pair;
        use crate::domain::settings::{BehaviorSettings, Settings};

        let new_state =
            |(old, new): (usize, usize), with_second_file: bool, max_diff_lines: usize| {
                let dir = tempfile::tempdir().expect("tempdir");
                let (left, right) = (dir.path().join("left"), dir.path().join("right"));
                std::fs::create_dir_all(&left).expect("create left");
                std::fs::create_dir_all(&right).expect("create right");
                std::fs::write(left.join("a.txt"), "old\n".repeat(old)).expect("write");
                std::fs::write(right.join("a.txt"), "new\n".repeat(new)).expect("write");
                if with_second_file {
                    std::fs::write(left.join("b.txt"), "x\n").expect("write");
                    std::fs::write(right.join("b.txt"), "y\n").expect("write");
                }
                let pairs = walk_and_pair(
                    &left,
                    &right,
                    false,
                    crate::domain::settings::RenameLimit::Fixed(0),
                )
                .expect("walk");
                let defaults = Settings::default();
                let settings = Settings {
                    behavior: BehaviorSettings {
                        max_diff_lines,
                        ..defaults.behavior
                    },
                    ..defaults
                };
                AppState::new(
                    Preload::new(pairs, None, settings),
                    eframe::egui::Context::default(),
                    FontVariants {
                        has_bold: false,
                        has_italic: false,
                        has_bold_italic: false,
                    },
                )
            };
        let unlimited = 0;

        for with_second_file in [true, false] {
            let s = new_state(
                (FIRST_FILE_SYNC_LINES, FIRST_FILE_SYNC_LINES),
                with_second_file,
                unlimited,
            );
            assert_eq!(s.diff_cache[&0].placeholder, None);

            // Over `max_diff_lines`, file 0 is a placeholder, built at once.
            let s = new_state((20, 20), with_second_file, 10);
            assert!(matches!(
                s.diff_cache[&0].placeholder,
                Some(Placeholder::TooLarge(_))
            ));
            if !with_second_file {
                assert!(s.all_loaded());
            }
        }

        // A lone large file must still start the background thread; one large
        // side is enough.
        let large = FIRST_FILE_SYNC_LINES + 1;
        for (lines, with_second_file) in [
            ((large, large), true),
            ((large, large), false),
            ((large, 1), false),
            ((1, large), false),
        ] {
            let mut s = new_state(lines, with_second_file, unlimited);
            assert!(!s.diff_cache.contains_key(&0));
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            while !s.diff_cache.contains_key(&0) {
                assert!(std::time::Instant::now() < deadline, "file 0 never arrived");
                std::thread::sleep(Duration::from_millis(5));
                s.poll_background();
            }
            assert_eq!(s.diff_cache[&0].placeholder, None);
            if !with_second_file {
                assert!(s.all_loaded());
            }
        }
    }

    /// State for `names` with every file but 0 still queued to build, and no workers.
    fn make_loading_state(names: &[&str]) -> AppState {
        AppState::new_for_test_loading(make_pairs(names), |i| i == 0)
    }

    /// The order the load workers would take the queued files in.
    fn load_order(s: &AppState) -> Vec<usize> {
        std::iter::from_fn(|| s.load_queue().next().map(|(i, _)| i)).collect()
    }

    #[test]
    fn loader_builds_every_queued_file() {
        let mut s = make_loading_state(&["a.rs", "b.rs", "c.rs"]);
        s.loader().run();
        s.poll_background();
        assert!(s.all_loaded());
        assert_eq!(s.diff_cache.len(), 3);
    }

    #[test]
    fn load_starts_around_the_selected_file_in_sidebar_order() {
        // Sidebar: a.rs (2), b/x.rs (1), b/y.rs (3), z.rs (0, selected and built).
        let s = make_loading_state(&["z.rs", "b/x.rs", "a.rs", "b/y.rs"]);
        // After z.rs comes a.rs (wrapping), then b/y.rs above it, then on down.
        assert_eq!(load_order(&s), [2, 3, 1]);
    }

    #[test]
    fn selecting_a_file_loads_it_and_its_neighbours_next() {
        let mut s = make_loading_state(&["a", "b", "c", "d", "e", "f"]);
        s.select_file(3);
        assert_eq!(load_order(&s), [3, 4, 2, 5, 1]);
    }

    #[test]
    fn quick_picker_preview_prioritizes_the_file_too() {
        let mut s = make_loading_state(&["a", "b", "c", "d", "e", "f"]);
        s.show_file_at(4, 0.0, 0.0);
        assert_eq!(load_order(&s)[0], 4);
    }

    #[test]
    fn excluding_a_dir_drops_its_queued_files_and_loading_still_completes() {
        let mut s = make_loading_state(&["a.rs", "src/b.rs", "src/c.rs", "x.rs"]);
        let in_flight = s.load_queue().next().map(|(i, _)| i);
        assert_eq!(in_flight, Some(1));
        s.exclude_dir(Path::new("src"));
        assert_eq!(load_order(&s), [3]);
        assert!(!s.all_loaded());
        for file in [1, 3] {
            s.bg_tx.send(BgMsg::Loaded(file, make_diff_data(vec![])));
        }
        s.poll_background();
        assert!(s.all_loaded());
        assert!(!s.diff_cache.contains_key(&1), "excluded while building");
    }

    /// Results for "x" with one match in each of `files`.
    fn search_results(files: &[usize]) -> SearchResults {
        use crate::domain::search::{FileMatches, SearchableFileData};
        let mut data = make_diff_data(vec![AlignedRow::RightOnly { right_line: 0 }]);
        data.new_lines = Arc::new(LineIndex::new("x".into()));
        let snapshot = SearchableFileData::from_diff_data(&data);
        SearchResults::new(
            files
                .iter()
                .map(|&f| FileMatches::search(f, snapshot.clone(), "x"))
                .collect(),
        )
    }

    #[test]
    fn poll_loaded_counts_progress() {
        let mut s = make_loading_state(&["a.rs", "b.rs", "c.rs"]);
        assert_eq!(s.load_progress(), (1, 3));
        s.bg_tx.send(BgMsg::Loaded(2, make_diff_data(vec![])));
        s.poll_background();
        assert_eq!(s.load_progress(), (2, 3));
        assert!(s.diff_cache.contains_key(&2));
    }

    #[test]
    fn poll_forced_clears_in_flight_and_backfills_stat() {
        let mut s = make_state(&["a.rs", "b.rs"]);
        s.force_computing.insert(1);
        s.diff_stats[1] = None;
        let stat = DiffStat {
            added: 3,
            deleted: 2,
        };
        s.bg_tx
            .send(BgMsg::Forced(1, make_diff_data(vec![]), Some(stat)));
        s.poll_background();
        assert!(s.force_computing.is_empty());
        assert!(s.diff_cache.contains_key(&1));
        assert_eq!(s.diff_stats[1].map(|st| st.added), Some(3));
        assert_eq!(s.cached_total_added, 3);
    }

    #[test]
    fn poll_search_applies_matching_query_and_drops_stale_one() {
        let mut s = make_state(&["a.rs"]);
        s.search.query = "x".into();
        s.search.searching = true;
        s.bg_tx
            .send(BgMsg::Search("old".into(), search_results(&[0])));
        s.poll_background();
        assert!(!s.search.searching);
        assert_eq!(s.search.total_matches(), 0);

        s.search.searching = true;
        s.bg_tx
            .send(BgMsg::Search("x".into(), search_results(&[0])));
        s.poll_background();
        assert!(!s.search.searching);
        assert_eq!(s.search.total_matches(), 1);
    }

    #[test]
    fn recover_turns_a_panic_into_none() {
        assert_eq!(recover(|| 7), Some(7));
        assert_eq!(recover(|| -> i32 { panic!("boom") }), None);
    }

    #[test]
    fn poll_failed_diffs_settle_like_successful_ones() {
        let mut s = make_loading_state(&["a.rs", "b.rs"]);
        let settings = s.settings.clone();
        s.force_computing.insert(0);
        s.diff_stats[0] = None;
        s.bg_tx.send(BgMsg::Loaded(1, failed_diff_data(&settings)));
        s.bg_tx
            .send(BgMsg::Forced(0, failed_diff_data(&settings), None));
        s.poll_background();
        assert!(s.all_loaded());
        assert!(s.force_computing.is_empty());
        assert!(s.diff_stats[0].is_none());
        assert_eq!(s.diff_cache[&0].placeholder, Some(Placeholder::Failed));
        assert_eq!(s.diff_cache[&1].placeholder, Some(Placeholder::Failed));
    }

    #[test]
    fn poll_forced_skips_files_excluded_while_computing() {
        let mut s = make_state(&["src/a.rs", "b.rs"]);
        s.force_computing.insert(0);
        s.exclude_dir(Path::new("src"));
        s.bg_tx.send(BgMsg::Forced(0, make_diff_data(vec![]), None));
        s.poll_background();
        assert!(s.force_computing.is_empty());
        assert!(!s.diff_cache.contains_key(&0));
    }
}
