use crate::domain::hunk::{AlignedRow, Hunk};
use std::ops::Range;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DiffMode {
    #[default]
    SideBySide,
    Unified,
}

/// Sub-row within a unified view row (for `Both { modified: true }` which expands to 2 rows).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnifiedSubRow {
    /// Single line (context, LeftOnly, RightOnly).
    Single,
    /// Old/deleted sub-row of a modified pair.
    Old,
    /// New/added sub-row of a modified pair.
    New,
}

fn unified_row_height(row: &AlignedRow) -> usize {
    match row {
        AlignedRow::Both { modified: true, .. } => 2,
        _ => 1,
    }
}

/// A foldable region of unchanged lines between two hunks.
#[derive(Debug, Clone)]
struct FoldRegion {
    /// Full range of data-row indices in the gap.
    full_range: Range<usize>,
    /// Context lines visible at the top of this region.
    visible_top: usize,
    /// Context lines visible at the bottom of this region.
    visible_bottom: usize,
    /// Whether expand-up is allowed (false for file-start).
    can_expand_up: bool,
    /// Whether expand-down is allowed (false for file-end).
    can_expand_down: bool,
}

impl FoldRegion {
    fn hidden_count(&self) -> usize {
        let len = self.full_range.len();
        len.saturating_sub(self.visible_top + self.visible_bottom)
    }

    fn is_collapsed(&self) -> bool {
        self.hidden_count() > 0
    }
}

/// A segment in the view: either visible data rows or a fold separator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    /// A contiguous range of visible data rows (indices into aligned_rows).
    Visible { data_range: Range<usize> },
    /// A fold separator replacing hidden rows.
    Fold {
        fold_id: usize,
        controls: FoldControls,
        /// Pre-formatted label, e.g. "35 lines hidden".
        label: String,
    },
}

/// The expand bars a fold separator shows, top to bottom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoldControls {
    /// One bar that reveals every hidden row (it resolves to expand-up).
    Single,
    Up,
    Down,
    Both,
}

impl FoldControls {
    pub fn has_up_bar(self) -> bool {
        matches!(self, Self::Single | Self::Up | Self::Both)
    }

    pub fn has_down_bar(self) -> bool {
        matches!(self, Self::Down | Self::Both)
    }

    fn bar_count(self) -> usize {
        usize::from(self.has_up_bar()) + usize::from(self.has_down_bar())
    }
}

/// Result of resolving a view-row index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedRow {
    /// A data row (index into aligned_rows).
    Data(usize),
    /// An expand-up fold separator row.
    ExpandUp { fold_id: usize },
    /// An expand-down fold separator row.
    ExpandDown { fold_id: usize },
}

#[derive(Debug, Clone)]
pub struct FoldState {
    /// Total number of data rows (aligned_rows.len()).
    total_data_rows: usize,
    /// Foldable regions computed from hunk gaps.
    regions: Vec<FoldRegion>,
    /// Ordered segments (rebuilt on fold changes).
    segments: Vec<Segment>,
    /// Cached total view rows (side-by-side).
    total_view_rows: usize,
    /// Lines of context around hunks.
    fold_context: usize,
    /// Lines revealed per expand click.
    fold_expand_step: usize,
    /// View-rows per fold separator.
    fold_row_height: usize,
    /// Prefix sum of unified view rows per data row, ignoring folds:
    /// `offsets[i]` covers data rows `0..i`.
    unified_offsets: Vec<usize>,
    /// Cached total view rows (unified).
    total_view_rows_unified: usize,
}

impl FoldState {
    /// Hunks must be sorted by `row_range.start`.
    pub fn new(
        aligned_rows: &[AlignedRow],
        hunks: &[Hunk],
        fold_context: usize,
        fold_expand_step: usize,
        fold_row_height: usize,
    ) -> Self {
        let total_data_rows = aligned_rows.len();
        let regions = compute_regions(total_data_rows, hunks, fold_context);
        let mut unified_offsets = Vec::with_capacity(total_data_rows + 1);
        unified_offsets.push(0);
        let mut acc = 0;
        for row in aligned_rows {
            acc += unified_row_height(row);
            unified_offsets.push(acc);
        }
        let mut state = FoldState {
            total_data_rows,
            regions,
            segments: Vec::new(),
            total_view_rows: 0,
            fold_context,
            fold_expand_step,
            fold_row_height,
            unified_offsets,
            total_view_rows_unified: 0,
        };
        state.rebuild();
        state
    }

    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    /// View rows each fold bar occupies.
    pub fn fold_row_height(&self) -> usize {
        self.fold_row_height
    }

    pub fn unified_offsets(&self) -> &[usize] {
        &self.unified_offsets
    }

    pub fn total_view_rows(&self, mode: DiffMode) -> usize {
        match mode {
            DiffMode::SideBySide => self.total_view_rows,
            DiffMode::Unified => self.total_view_rows_unified,
        }
    }

    pub fn segment_height(&self, seg: &Segment, mode: DiffMode) -> usize {
        match seg {
            Segment::Visible { data_range } => {
                self.view_rows_between(data_range.start, data_range.end, mode)
            }
            Segment::Fold { controls, .. } => controls.bar_count() * self.fold_row_height,
        }
    }

    /// View rows taken by data rows `from..to`.
    fn view_rows_between(&self, from: usize, to: usize, mode: DiffMode) -> usize {
        match mode {
            DiffMode::SideBySide => to - from,
            DiffMode::Unified => self.unified_offsets[to] - self.unified_offsets[from],
        }
    }

    /// The data row (and unified sub-row) `offset` view rows into `range`.
    /// `offset` must be less than the range's height in `mode`.
    fn data_row_at(
        &self,
        range: &Range<usize>,
        offset: usize,
        mode: DiffMode,
    ) -> (usize, UnifiedSubRow) {
        match mode {
            DiffMode::SideBySide => (range.start + offset, UnifiedSubRow::Single),
            DiffMode::Unified => {
                let offsets = &self.unified_offsets;
                let target = offsets[range.start] + offset;
                // Last row starting at or before the target.
                let idx =
                    range.start + offsets[range.clone()].partition_point(|&o| o <= target) - 1;
                let sub = match (offsets[idx + 1] - offsets[idx], target == offsets[idx]) {
                    (2, true) => UnifiedSubRow::Old,
                    (2, false) => UnifiedSubRow::New,
                    _ => UnifiedSubRow::Single,
                };
                (idx, sub)
            }
        }
    }

    /// What `view_row` shows: a data row (with its unified sub-row) or a fold bar.
    pub fn resolve_view_row(
        &self,
        view_row: usize,
        mode: DiffMode,
    ) -> (ResolvedRow, UnifiedSubRow) {
        let mut remaining = view_row;
        for seg in &self.segments {
            let h = self.segment_height(seg, mode);
            if remaining < h {
                return match seg {
                    Segment::Visible { data_range } => {
                        let (idx, sub) = self.data_row_at(data_range, remaining, mode);
                        (ResolvedRow::Data(idx), sub)
                    }
                    Segment::Fold {
                        fold_id, controls, ..
                    } => {
                        let fold_id = *fold_id;
                        let bar = if controls.has_up_bar() && remaining < self.fold_row_height {
                            ResolvedRow::ExpandUp { fold_id }
                        } else {
                            ResolvedRow::ExpandDown { fold_id }
                        };
                        (bar, UnifiedSubRow::Single)
                    }
                };
            }
            remaining -= h;
        }
        (
            ResolvedRow::Data(self.total_data_rows.saturating_sub(1)),
            UnifiedSubRow::Single,
        )
    }

    /// The data row at `view_row`. On a fold bar, the last data row before the
    /// hidden range, or row 0 (itself hidden) for a fold at the file start.
    pub fn view_row_to_data_row(&self, view_row: usize, mode: DiffMode) -> usize {
        let mut remaining = view_row;
        let mut last_data_end = 0usize;
        for seg in &self.segments {
            let h = self.segment_height(seg, mode);
            if remaining < h {
                return match seg {
                    Segment::Visible { data_range } => {
                        self.data_row_at(data_range, remaining, mode).0
                    }
                    Segment::Fold { .. } => last_data_end.saturating_sub(1),
                };
            }
            if let Segment::Visible { data_range } = seg {
                last_data_end = data_range.end;
            }
            remaining -= h;
        }
        self.total_data_rows.saturating_sub(1)
    }

    /// The view row showing `data_idx`, or None if it's folded away.
    pub fn data_to_view_row(&self, data_idx: usize, mode: DiffMode) -> Option<usize> {
        let mut view_row = 0;
        for seg in &self.segments {
            if let Segment::Visible { data_range } = seg
                && data_range.contains(&data_idx)
            {
                return Some(view_row + self.view_rows_between(data_range.start, data_idx, mode));
            }
            view_row += self.segment_height(seg, mode);
        }
        None
    }

    /// Data rows at the start of `data_range` that end within its first
    /// `view_rows` unified view rows, so the renderer can jump to the scroll
    /// window in O(log n).
    pub fn unified_rows_before(&self, data_range: &Range<usize>, view_rows: usize) -> usize {
        let offsets = &self.unified_offsets;
        let target = offsets[data_range.start] + view_rows;
        offsets[data_range.start + 1..=data_range.end].partition_point(|&end| end <= target)
    }

    pub fn expand_up(&mut self, fold_id: usize) {
        if let Some(r) = self.regions.get_mut(fold_id) {
            if !r.can_expand_up {
                return;
            }
            let max = r.full_range.len().saturating_sub(r.visible_bottom);
            r.visible_top = (r.visible_top + self.fold_expand_step).min(max);
            self.rebuild();
        }
    }

    pub fn expand_down(&mut self, fold_id: usize) {
        if let Some(r) = self.regions.get_mut(fold_id) {
            if !r.can_expand_down {
                return;
            }
            let max = r.full_range.len().saturating_sub(r.visible_top);
            r.visible_bottom = (r.visible_bottom + self.fold_expand_step).min(max);
            self.rebuild();
        }
    }

    /// Fold all regions back to default context.
    pub fn fold_all(&mut self) {
        for r in &mut self.regions {
            r.visible_top = if r.can_expand_up {
                self.fold_context
            } else {
                0
            };
            r.visible_bottom = if r.can_expand_down {
                self.fold_context
            } else {
                0
            };
        }
        self.rebuild();
    }

    pub fn unfold_all(&mut self) {
        for r in &mut self.regions {
            r.visible_top = r.full_range.len();
            r.visible_bottom = 0;
        }
        self.rebuild();
    }

    /// Expand the fold hiding `data_idx`. Returns false if it was already visible.
    pub fn expose_data_row(&mut self, data_idx: usize) -> bool {
        let region_idx = self.regions.iter().position(|r| {
            if !r.is_collapsed() {
                return false;
            }
            let hidden_start = r.full_range.start + r.visible_top;
            let hidden_end = r.full_range.end.saturating_sub(r.visible_bottom);
            (hidden_start..hidden_end).contains(&data_idx)
        });
        let Some(rid) = region_idx else {
            return false;
        };

        // Reveal a window centered on the target; rows outside it stay folded.
        let window = self.fold_expand_step + 2 * self.fold_context;
        let half = window / 2;

        let r = &self.regions[rid];
        let rs = r.full_range.start;
        let re = r.full_range.end;
        let orig_top = r.visible_top;
        let orig_bottom = r.visible_bottom;
        let can_up = r.can_expand_up;
        let can_down = r.can_expand_down;

        let win_start = data_idx.saturating_sub(half).max(rs);
        let win_end = (data_idx + half + 1).min(re);

        let hidden_before_start = rs + orig_top;
        let hidden_after_end = re.saturating_sub(orig_bottom);

        let before_len = win_start.saturating_sub(rs);
        let after_len = re.saturating_sub(win_end);

        let before_hidden = win_start.saturating_sub(hidden_before_start);
        let after_hidden = hidden_after_end.saturating_sub(win_end);

        let mut new_regions: Vec<FoldRegion> = Vec::new();

        if before_hidden > 0 && before_len > 0 {
            new_regions.push(FoldRegion {
                full_range: rs..win_start,
                visible_top: orig_top,
                visible_bottom: 0, // window edge takes over
                can_expand_up: can_up,
                can_expand_down: true,
            });
        }

        if after_hidden > 0 && after_len > 0 {
            new_regions.push(FoldRegion {
                full_range: win_end..re,
                visible_top: 0, // window edge takes over
                visible_bottom: orig_bottom,
                can_expand_up: true,
                can_expand_down: can_down,
            });
        }

        self.regions.splice(rid..=rid, new_regions);

        self.rebuild();
        true
    }

    /// Rebuild segments from current region state. O(R).
    fn rebuild(&mut self) {
        self.segments.clear();
        let mut cursor = 0usize;

        for (id, region) in self.regions.iter().enumerate() {
            let s = region.full_range.start;
            let e = region.full_range.end;
            let t = region.visible_top;
            let b = region.visible_bottom;
            let visible_top_end = s + t;
            let visible_bot_start = e.saturating_sub(b);

            if cursor < visible_top_end {
                self.segments.push(Segment::Visible {
                    data_range: cursor..visible_top_end,
                });
            }

            if region.is_collapsed() {
                let hidden = region.hidden_count();
                // One expand-up click reveals everything when it fits in a step.
                let controls = match (region.can_expand_up, region.can_expand_down) {
                    (true, _) if hidden <= self.fold_expand_step => FoldControls::Single,
                    (true, true) => FoldControls::Both,
                    (true, false) => FoldControls::Up,
                    (false, true) => FoldControls::Down,
                    (false, false) => unreachable!("a fold region borders at least one hunk"),
                };
                self.segments.push(Segment::Fold {
                    fold_id: id,
                    controls,
                    label: format!("{hidden} lines hidden"),
                });
            }

            // The visible bottom rows are emitted by the next iteration or the
            // trailing segment.
            cursor = visible_bot_start;
        }

        if cursor < self.total_data_rows {
            self.segments.push(Segment::Visible {
                data_range: cursor..self.total_data_rows,
            });
        }

        let total = |mode| {
            self.segments
                .iter()
                .map(|s| self.segment_height(s, mode))
                .sum()
        };
        (self.total_view_rows, self.total_view_rows_unified) =
            (total(DiffMode::SideBySide), total(DiffMode::Unified));
    }
}

/// Compute fold regions from hunk gaps.
fn compute_regions(total_data_rows: usize, hunks: &[Hunk], fold_context: usize) -> Vec<FoldRegion> {
    if hunks.is_empty() {
        return Vec::new();
    }

    let mut regions = Vec::new();
    let num_gaps = hunks.len() + 1;

    for i in 0..num_gaps {
        let gap_start = if i == 0 {
            0
        } else {
            hunks[i - 1].row_range.end
        };
        let gap_end = if i == hunks.len() {
            total_data_rows
        } else {
            hunks[i].row_range.start
        };

        if gap_start >= gap_end {
            continue;
        }

        let is_first = i == 0;
        let is_last = i == hunks.len();
        let top_ctx = if is_first { 0 } else { fold_context };
        let bot_ctx = if is_last { 0 } else { fold_context };

        let gap_len = gap_end - gap_start;
        if gap_len > top_ctx + bot_ctx {
            regions.push(FoldRegion {
                full_range: gap_start..gap_end,
                visible_top: top_ctx,
                visible_bottom: bot_ctx,
                can_expand_up: !is_first,
                can_expand_down: !is_last,
            });
        }
    }

    regions
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn make_hunks(ranges: &[(usize, usize)]) -> Vec<Hunk> {
        ranges
            .iter()
            .map(|(s, e)| Hunk { row_range: *s..*e })
            .collect()
    }

    /// context=5, expand_step=20, row_height=2.
    fn fold_with(rows: &[AlignedRow], hunks: &[Hunk]) -> FoldState {
        FoldState::new(rows, hunks, 5, 20, 2)
    }

    /// Like `fold_with`, over `total` unmodified context rows.
    fn test_fold(total: usize, hunks: &[Hunk]) -> FoldState {
        fold_with(&make_aligned_rows(&"C".repeat(total)), hunks)
    }

    fn fold_controls(fs: &FoldState) -> Vec<FoldControls> {
        fs.segments()
            .iter()
            .filter_map(|s| match s {
                Segment::Fold { controls, .. } => Some(*controls),
                Segment::Visible { .. } => None,
            })
            .collect()
    }

    #[test]
    fn test_fold_controls() {
        // Small gaps (hidden <= expand_step of 20) collapse to a single bar
        // unless they can only expand down (file start).
        let fs = test_fold(50, &make_hunks(&[(10, 11), (30, 31)]));
        assert_eq!(
            fold_controls(&fs),
            [
                FoldControls::Down,
                FoldControls::Single,
                FoldControls::Single
            ]
        );

        let fs = test_fold(130, &make_hunks(&[(40, 41), (90, 91)]));
        assert_eq!(
            fold_controls(&fs),
            [FoldControls::Down, FoldControls::Both, FoldControls::Up]
        );
    }

    #[test]
    fn test_single_fold_expands_fully_with_expand_up() {
        let mut fs = test_fold(50, &make_hunks(&[(10, 11), (30, 31)]));
        assert_eq!(fold_controls(&fs)[1], FoldControls::Single);
        fs.expand_up(1);
        assert_eq!(
            fold_controls(&fs),
            [FoldControls::Down, FoldControls::Single]
        );
    }

    #[test]
    fn test_no_hunks_no_folding() {
        let fs = test_fold(100, &[]);
        assert_eq!(fs.total_view_rows, 100);
        assert_eq!(fs.segments().len(), 1);
        assert_eq!(fs.segments()[0], Segment::Visible { data_range: 0..100 });
    }

    #[test]
    fn test_single_hunk_middle() {
        // File-start and file-end gaps keep context only on their hunk side.
        let hunks = make_hunks(&[(40, 50)]);
        let fs = test_fold(100, &hunks);

        assert_eq!(fs.segments().len(), 3);
        assert_eq!(
            fs.segments()[0],
            Segment::Fold {
                fold_id: 0,
                controls: FoldControls::Down,
                label: "35 lines hidden".to_string(),
            }
        );
        assert_eq!(fs.segments()[1], Segment::Visible { data_range: 35..55 });
        assert_eq!(
            fs.segments()[2],
            Segment::Fold {
                fold_id: 1,
                controls: FoldControls::Up,
                label: "45 lines hidden".to_string(),
            }
        );
        // Heights: 2 + 20 + 2 = 24
        assert_eq!(fs.total_view_rows, 24);
    }

    #[test]
    fn test_view_row_to_data_row_on_fold_at_start() {
        // Segments: Fold(0, 35 hidden) | Visible(35..55) | Fold(1, 45 hidden)
        let hunks = make_hunks(&[(40, 50)]);
        let fs = test_fold(100, &hunks);

        assert_eq!(fs.view_row_to_data_row(0, DiffMode::SideBySide), 0);
        assert_eq!(fs.view_row_to_data_row(1, DiffMode::SideBySide), 0);
        assert_eq!(fs.view_row_to_data_row(2, DiffMode::SideBySide), 35);
        assert_eq!(fs.view_row_to_data_row(3, DiffMode::SideBySide), 36);
    }

    #[test]
    fn test_view_row_to_data_row_on_fold_at_end() {
        let hunks = make_hunks(&[(40, 50)]);
        let fs = test_fold(100, &hunks);

        // The fold bar maps to the last visible row before it.
        assert_eq!(fs.view_row_to_data_row(22, DiffMode::SideBySide), 54);
    }

    #[test]
    fn test_next_hunk_from_initial_fold() {
        use crate::domain::hunk::next_hunk_row;
        let hunks = make_hunks(&[(40, 50)]);
        let fs = test_fold(100, &hunks);

        let data_row = fs.view_row_to_data_row(0, DiffMode::SideBySide);
        assert_eq!(data_row, 0);
        let next = next_hunk_row(&hunks, data_row);
        assert_eq!(next, Some(40));
        let view = fs.data_to_view_row(40, DiffMode::SideBySide).unwrap();
        assert_eq!(view, 7); // fold(2) + (40-35) = 7
    }

    #[test]
    fn test_small_gap_not_folded() {
        // An 8-row gap fits within 5 + 5 context rows.
        let hunks = make_hunks(&[(0, 10), (18, 30)]);
        let fs = test_fold(30, &hunks);

        assert_eq!(fs.segments().len(), 1);
        assert_eq!(fs.segments()[0], Segment::Visible { data_range: 0..30 });
        assert_eq!(fs.total_view_rows, 30);
    }

    #[test]
    fn test_resolve_view_row() {
        let hunks = make_hunks(&[(40, 50)]);
        let fs = test_fold(100, &hunks);

        assert_eq!(
            fs.resolve_view_row(0, DiffMode::SideBySide).0,
            ResolvedRow::ExpandDown { fold_id: 0 }
        );
        assert_eq!(
            fs.resolve_view_row(1, DiffMode::SideBySide).0,
            ResolvedRow::ExpandDown { fold_id: 0 }
        );

        assert_eq!(
            fs.resolve_view_row(2, DiffMode::SideBySide).0,
            ResolvedRow::Data(35)
        );

        assert_eq!(
            fs.resolve_view_row(21, DiffMode::SideBySide).0,
            ResolvedRow::Data(54)
        );

        assert_eq!(
            fs.resolve_view_row(22, DiffMode::SideBySide).0,
            ResolvedRow::ExpandUp { fold_id: 1 }
        );
    }

    #[test]
    fn test_data_to_view_row() {
        let hunks = make_hunks(&[(40, 50)]);
        let fs = test_fold(100, &hunks);

        assert_eq!(fs.data_to_view_row(0, DiffMode::SideBySide), None);

        assert_eq!(fs.data_to_view_row(35, DiffMode::SideBySide), Some(2));

        assert_eq!(fs.data_to_view_row(45, DiffMode::SideBySide), Some(12));

        assert_eq!(fs.data_to_view_row(55, DiffMode::SideBySide), None);

        assert_eq!(fs.data_to_view_row(99, DiffMode::SideBySide), None);
    }

    #[test]
    fn test_expand_up() {
        let hunks = make_hunks(&[(40, 50)]);
        let mut fs = test_fold(100, &hunks);

        let old_total = fs.total_view_rows;
        fs.expand_up(1);
        assert_eq!(fs.total_view_rows, old_total + 20);

        assert!(fs.data_to_view_row(55, DiffMode::SideBySide).is_some());
    }

    #[test]
    fn test_expand_down() {
        let hunks = make_hunks(&[(40, 50)]);
        let mut fs = test_fold(100, &hunks);

        let old_total = fs.total_view_rows;
        fs.expand_down(0);
        assert_eq!(fs.total_view_rows, old_total + 20);
    }

    #[test]
    fn test_expand_up_on_file_start_noop() {
        let hunks = make_hunks(&[(40, 50)]);
        let mut fs = test_fold(100, &hunks);
        let old_total = fs.total_view_rows;
        fs.expand_up(0);
        assert_eq!(fs.total_view_rows, old_total);
    }

    #[test]
    fn test_fold_all_unfold_all() {
        let hunks = make_hunks(&[(40, 50)]);
        let mut fs = test_fold(100, &hunks);

        fs.unfold_all();
        assert_eq!(fs.total_view_rows, 100);
        for i in 0..100 {
            assert!(
                fs.data_to_view_row(i, DiffMode::SideBySide).is_some(),
                "row {i} should be visible"
            );
        }

        fs.fold_all();
        assert_eq!(fs.total_view_rows, 24);
    }

    #[test]
    fn test_multiple_hunks() {
        let hunks = make_hunks(&[(10, 20), (80, 90)]);
        let fs = test_fold(100, &hunks);

        // Fold(2) + Visible(5..25) + Fold with both bars(4) + Visible(75..95) + Fold(2).

        assert_eq!(fs.segments().len(), 5);
        assert_eq!(fs.total_view_rows, 48);
    }

    #[test]
    fn test_expand_fully_removes_fold() {
        let hunks = make_hunks(&[(5, 10), (25, 30)]);
        let mut fs = test_fold(30, &hunks);

        // Region 0 is the 10..25 gap; the 0..5 gap is too short to fold.
        assert_eq!(fold_controls(&fs), vec![FoldControls::Single]);

        fs.expand_up(0);
        assert_eq!(fold_controls(&fs), vec![]);
        assert_eq!(fs.total_view_rows, 30);
    }

    #[test]
    fn test_adjacent_hunks_no_gap() {
        let hunks = make_hunks(&[(10, 20), (20, 30)]);
        let fs = test_fold(50, &hunks);

        // Fold(2) + Visible(5..35) + Fold(2).
        assert_eq!(fs.segments().len(), 3);
        assert_eq!(fs.total_view_rows, 34);
    }

    #[test]
    fn test_hunk_at_file_start() {
        let hunks = make_hunks(&[(0, 10)]);
        let fs = test_fold(50, &hunks);

        assert_eq!(fs.segments().len(), 2);
        assert_eq!(fs.segments()[0], Segment::Visible { data_range: 0..15 });
    }

    #[test]
    fn test_hunk_at_file_end() {
        let hunks = make_hunks(&[(40, 50)]);
        let fs = test_fold(50, &hunks);

        assert_eq!(fs.segments().len(), 2);
        assert_eq!(fs.segments()[1], Segment::Visible { data_range: 35..50 });
    }

    // ── Unified mode tests ──

    fn make_aligned_rows(spec: &str) -> Vec<AlignedRow> {
        let mut left = 0usize;
        let mut right = 0usize;
        spec.chars()
            .map(|c| match c {
                'C' => {
                    let r = AlignedRow::Both {
                        left_line: left,
                        right_line: right,
                        modified: false,
                    };
                    left += 1;
                    right += 1;
                    r
                }
                'M' => {
                    let r = AlignedRow::Both {
                        left_line: left,
                        right_line: right,
                        modified: true,
                    };
                    left += 1;
                    right += 1;
                    r
                }
                'L' => {
                    let r = AlignedRow::LeftOnly { left_line: left };
                    left += 1;
                    r
                }
                'R' => {
                    let r = AlignedRow::RightOnly { right_line: right };
                    right += 1;
                    r
                }
                _ => panic!("unknown spec char: {c}"),
            })
            .collect()
    }

    #[test]
    fn test_unified_offsets_all_context() {
        let rows = make_aligned_rows("CCCCC");
        let fs = fold_with(&rows, &[]);
        let offsets = fs.unified_offsets();
        assert_eq!(offsets, &[0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn test_unified_offsets_with_modified() {
        let rows = make_aligned_rows("CMC");
        let hunks = make_hunks(&[(1, 2)]);
        let fs = fold_with(&rows, &hunks);
        let offsets = fs.unified_offsets();
        assert_eq!(offsets, &[0, 1, 3, 4]);
    }

    #[test]
    fn test_unified_rows_before() {
        // Heights: C=1 M=2 C=1 M=2 C=1 → offsets [0, 1, 3, 4, 6, 7].
        let rows = make_aligned_rows("CMCMC");
        let fs = fold_with(&rows, &make_hunks(&[(0, 5)]));

        let range = 0..5;
        assert_eq!(fs.unified_rows_before(&range, 0), 0);
        // Row 0 (height 1) ends exactly at 1 view row → entirely before.
        assert_eq!(fs.unified_rows_before(&range, 1), 1);
        // Row 1 (modified, height 2) straddles → still kept.
        assert_eq!(fs.unified_rows_before(&range, 2), 1);
        assert_eq!(fs.unified_rows_before(&range, 3), 2);
        assert_eq!(fs.unified_rows_before(&range, 6), 4);
        // Whole segment before the window.
        assert_eq!(fs.unified_rows_before(&range, 7), 5);

        // Sub-range starting mid-file: offsets are relative to range start.
        let sub = 2..5; // heights 1, 2, 1
        assert_eq!(fs.unified_rows_before(&sub, 0), 0);
        assert_eq!(fs.unified_rows_before(&sub, 1), 1);
        assert_eq!(fs.unified_rows_before(&sub, 2), 1);
        assert_eq!(fs.unified_rows_before(&sub, 3), 2);
    }

    #[test]
    fn test_unified_offsets_left_right_only() {
        let rows = make_aligned_rows("CLRC");
        let hunks = make_hunks(&[(1, 3)]);
        let fs = fold_with(&rows, &hunks);
        let offsets = fs.unified_offsets();
        assert_eq!(offsets, &[0, 1, 2, 3, 4]);
    }

    #[test]
    fn test_unified_total_view_rows() {
        let rows = make_aligned_rows("CCCCCM");
        let hunks = make_hunks(&[(5, 6)]);
        let fs = fold_with(&rows, &hunks);
        let total = fs.total_view_rows(DiffMode::Unified);
        assert_eq!(total, 7);
    }

    #[test]
    fn test_unified_resolve_context_row() {
        let rows = make_aligned_rows("CCC");
        let fs = fold_with(&rows, &[]);
        let (resolved, sub) = fs.resolve_view_row(1, DiffMode::Unified);
        assert_eq!(resolved, ResolvedRow::Data(1));
        assert_eq!(sub, UnifiedSubRow::Single);
    }

    #[test]
    fn test_unified_resolve_modified_sub_rows() {
        let rows = make_aligned_rows("CMC");
        let hunks = make_hunks(&[(1, 2)]);
        let fs = fold_with(&rows, &hunks);

        let (r, s) = fs.resolve_view_row(0, DiffMode::Unified);
        assert_eq!(r, ResolvedRow::Data(0));
        assert_eq!(s, UnifiedSubRow::Single);

        let (r, s) = fs.resolve_view_row(1, DiffMode::Unified);
        assert_eq!(r, ResolvedRow::Data(1));
        assert_eq!(s, UnifiedSubRow::Old);

        let (r, s) = fs.resolve_view_row(2, DiffMode::Unified);
        assert_eq!(r, ResolvedRow::Data(1));
        assert_eq!(s, UnifiedSubRow::New);

        let (r, s) = fs.resolve_view_row(3, DiffMode::Unified);
        assert_eq!(r, ResolvedRow::Data(2));
        assert_eq!(s, UnifiedSubRow::Single);
    }

    #[test]
    fn test_unified_data_to_view_row() {
        let rows = make_aligned_rows("CMC");
        let hunks = make_hunks(&[(1, 2)]);
        let fs = fold_with(&rows, &hunks);

        assert_eq!(fs.data_to_view_row(0, DiffMode::Unified), Some(0));
        assert_eq!(fs.data_to_view_row(1, DiffMode::Unified), Some(1));
        assert_eq!(fs.data_to_view_row(2, DiffMode::Unified), Some(3));
    }

    #[test]
    fn test_unified_view_row_to_data_row() {
        let rows = make_aligned_rows("CMC");
        let hunks = make_hunks(&[(1, 2)]);
        let fs = fold_with(&rows, &hunks);

        assert_eq!(fs.view_row_to_data_row(0, DiffMode::Unified), 0);
        assert_eq!(fs.view_row_to_data_row(1, DiffMode::Unified), 1);
        assert_eq!(fs.view_row_to_data_row(2, DiffMode::Unified), 1);
        assert_eq!(fs.view_row_to_data_row(3, DiffMode::Unified), 2);
    }

    #[test]
    fn test_unified_all_modified() {
        let rows = make_aligned_rows("MMM");
        let hunks = make_hunks(&[(0, 3)]);
        let fs = fold_with(&rows, &hunks);
        let total = fs.total_view_rows(DiffMode::Unified);
        assert_eq!(total, 6);

        let (r, s) = fs.resolve_view_row(4, DiffMode::Unified);
        assert_eq!(r, ResolvedRow::Data(2));
        assert_eq!(s, UnifiedSubRow::Old);
        let (r, s) = fs.resolve_view_row(5, DiffMode::Unified);
        assert_eq!(r, ResolvedRow::Data(2));
        assert_eq!(s, UnifiedSubRow::New);
    }

    #[test]
    fn test_unified_empty_file() {
        let rows: Vec<AlignedRow> = vec![];
        let fs = fold_with(&rows, &[]);
        let total = fs.total_view_rows(DiffMode::Unified);
        assert_eq!(total, 0);
    }

    #[test]
    fn test_unified_total_tracks_fold_mutation() {
        let spec = format!("{}{}{}", "C".repeat(40), "M".repeat(10), "C".repeat(50));
        let rows = make_aligned_rows(&spec);
        let mut fs = fold_with(&rows, &make_hunks(&[(40, 50)]));
        // fold(2) + 5 context + 10 modified × 2 + 5 context + fold(2).
        assert_eq!(fs.total_view_rows(DiffMode::Unified), 34);

        // Revealing 20 more context rows above the hunk keeps the fold bar.
        fs.expand_down(0);
        assert_eq!(fs.total_view_rows(DiffMode::Unified), 54);
        assert_eq!(fs.data_to_view_row(15, DiffMode::Unified), Some(2));

        fs.fold_all();
        assert_eq!(fs.total_view_rows(DiffMode::Unified), 34);

        // Splitting the leading fold leaves the hunk visible: unified is still
        // side-by-side plus one row per modified row.
        assert!(fs.expose_data_row(10));
        assert!(fs.data_to_view_row(10, DiffMode::Unified).is_some());
        assert_eq!(
            fs.total_view_rows(DiffMode::Unified),
            fs.total_view_rows + 10
        );
    }

    #[test]
    fn test_unified_last_row_modified_fence_post() {
        let rows = make_aligned_rows("CCM");
        let hunks = make_hunks(&[(2, 3)]);
        let fs = fold_with(&rows, &hunks);

        let total = fs.total_view_rows(DiffMode::Unified);
        assert_eq!(total, 4);

        let (r, s) = fs.resolve_view_row(3, DiffMode::Unified);
        assert_eq!(r, ResolvedRow::Data(2));
        assert_eq!(s, UnifiedSubRow::New);
    }

    #[test]
    fn test_unified_with_active_folds() {
        let mut rows = Vec::new();
        for i in 0..100usize {
            if (40..50).contains(&i) {
                rows.push(AlignedRow::Both {
                    left_line: i,
                    right_line: i,
                    modified: true,
                });
            } else {
                rows.push(AlignedRow::Both {
                    left_line: i,
                    right_line: i,
                    modified: false,
                });
            }
        }
        let hunks = make_hunks(&[(40, 50)]);
        let fs = fold_with(&rows, &hunks);

        assert_eq!(fs.total_view_rows, 24);

        // The 10 modified rows take 20 view rows in unified.
        let total = fs.total_view_rows(DiffMode::Unified);
        assert_eq!(total, 34);

        assert_eq!(fs.data_to_view_row(0, DiffMode::Unified), None);

        assert_eq!(fs.data_to_view_row(35, DiffMode::Unified), Some(2));

        assert_eq!(fs.data_to_view_row(40, DiffMode::Unified), Some(7));

        let (r, _) = fs.resolve_view_row(0, DiffMode::Unified);
        assert!(matches!(r, ResolvedRow::ExpandDown { .. }));

        let (r, s) = fs.resolve_view_row(2, DiffMode::Unified);
        assert_eq!(r, ResolvedRow::Data(35));
        assert_eq!(s, UnifiedSubRow::Single);

        let dr = fs.view_row_to_data_row(0, DiffMode::Unified);
        assert!(dr < 100);
    }

    #[test]
    fn test_unified_data_to_view_row_hidden_returns_none() {
        let mut rows = Vec::new();
        for i in 0..100usize {
            if (40..50).contains(&i) {
                rows.push(AlignedRow::Both {
                    left_line: i,
                    right_line: i,
                    modified: true,
                });
            } else {
                rows.push(AlignedRow::Both {
                    left_line: i,
                    right_line: i,
                    modified: false,
                });
            }
        }
        let hunks = make_hunks(&[(40, 50)]);
        let fs = fold_with(&rows, &hunks);

        assert_eq!(fs.data_to_view_row(10, DiffMode::Unified), None);
        assert_eq!(fs.data_to_view_row(99, DiffMode::Unified), None);
    }

    // --- expose_data_row tests ---

    #[test]
    fn test_expose_data_row_already_visible() {
        let hunks = make_hunks(&[(40, 50)]);
        let mut fs = test_fold(100, &hunks);
        assert!(!fs.expose_data_row(45));
    }

    #[test]
    fn test_expose_data_row_in_folded_region() {
        let hunks = make_hunks(&[(40, 50)]);
        let mut fs = test_fold(100, &hunks);
        let before_rows = fs.total_view_rows;

        assert!(fs.expose_data_row(15));
        assert!(fs.total_view_rows > before_rows);
        assert!(
            fs.segments()
                .iter()
                .any(|s| matches!(s, Segment::Visible { data_range } if data_range.contains(&15)))
        );
    }

    #[test]
    fn test_expose_data_row_splits_fold() {
        let hunks = make_hunks(&[(100, 110)]);
        let mut fs = test_fold(200, &hunks);
        let regions_before = fs.regions.len();

        assert!(fs.expose_data_row(50));
        assert!(fs.regions.len() >= regions_before);
    }

    #[test]
    fn test_expose_data_row_near_fold_edge() {
        let hunks = make_hunks(&[(40, 50)]);
        let mut fs = test_fold(100, &hunks);
        assert!(fs.expose_data_row(33));
    }

    #[test]
    fn test_expose_data_row_out_of_range() {
        let hunks = make_hunks(&[(40, 50)]);
        let mut fs = test_fold(100, &hunks);
        assert!(!fs.expose_data_row(200));
    }
}
