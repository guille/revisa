use crate::domain::diff::{
    DiffStat, LineDiff, diff_inline, diff_lines, diff_stat, leading_equal_lines,
};
use crate::domain::file_pair::FilePair;
use crate::domain::fold::FoldState;
use crate::domain::hunk::{AlignedRow, Hunk, build_aligned_rows, extract_hunks};
use crate::highlight::{
    DiffBg, DiffBgColors, Highlighter, SpanStyle, StyleInterner, StyledRows, StyledSpan,
    compose_line,
};
use std::fs;
use std::path::Path;
use std::sync::Arc;

/// Default number of context lines around each hunk.
const HUNK_CONTEXT: usize = 3;

/// Compact line-indexed view over owned content. Stores the full text once
/// and a vector of byte offsets marking line starts, avoiding per-line heap
/// allocations entirely. Two allocations total: one for the content `String`,
/// one for the offsets `Vec<u32>`.
#[derive(Clone)]
pub struct LineIndex {
    /// The full file content.
    content: String,
    /// Byte offsets of each line start. `offsets[i]` is the start of line `i`.
    /// An implicit sentinel at `content.len()` marks the end of the last line.
    offsets: Vec<u32>,
    /// Whether the content ends with a newline (cached to avoid per-access check).
    trailing_newline: bool,
}

impl LineIndex {
    /// Build a `LineIndex` from owned content.
    pub fn new(content: String) -> Self {
        let mut offsets = Vec::new();
        let mut pos = 0usize;
        for line in content.split('\n') {
            offsets.push(pos as u32);
            pos += line.len() + 1; // +1 for the '\n'
        }
        let trailing_newline = content.ends_with('\n');
        // Remove trailing empty line caused by trailing newline.
        if trailing_newline && offsets.len() > 1 {
            offsets.pop();
        }
        // Empty content → no lines.
        if content.is_empty() {
            offsets.clear();
        }
        Self {
            content,
            offsets,
            trailing_newline,
        }
    }

    /// Build an empty `LineIndex` (no content, no lines).
    pub fn empty() -> Self {
        Self {
            content: String::new(),
            offsets: Vec::new(),
            trailing_newline: false,
        }
    }

    /// The full content this index was built over.
    #[inline]
    pub fn content(&self) -> &str {
        &self.content
    }

    /// Number of lines.
    #[inline]
    pub fn len(&self) -> usize {
        self.offsets.len()
    }

    /// Whether there are no lines.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.offsets.is_empty()
    }

    /// Get line text by 0-based index. Returns `None` if out of bounds.
    ///
    /// Matches `str::lines`, which drops the `\r` of a `\r\n` pair but keeps a
    /// `\r` that ends the content without a newline after it. Everything that
    /// styles a line measures it with `str::lines`, so a longer answer here
    /// would put bytes on screen that no span covers.
    #[inline]
    pub fn get(&self, idx: usize) -> Option<&str> {
        if idx >= self.offsets.len() {
            return None;
        }
        let start = self.offsets[idx] as usize;
        let (mut end, newline_terminated) = if idx + 1 < self.offsets.len() {
            // Next line start minus 1 (the '\n')
            (self.offsets[idx + 1] as usize - 1, true)
        } else if self.trailing_newline {
            (self.content.len() - 1, true)
        } else {
            (self.content.len(), false)
        };
        if newline_terminated && end > start && self.content.as_bytes()[end - 1] == b'\r' {
            end -= 1;
        }
        Some(&self.content[start..end])
    }

    /// Get line text by 0-based index, returning `""` if out of bounds.
    #[inline]
    pub fn line(&self, idx: usize) -> &str {
        self.get(idx).unwrap_or("")
    }
}

/// Per-file computed diff data, cached after first load.
pub struct FileDiffData {
    // Arc-shared with `SearchableFileData` so search snapshots are cheap.
    pub old_lines: Arc<LineIndex>,
    pub new_lines: Arc<LineIndex>,
    pub aligned_rows: Arc<Vec<AlignedRow>>,
    pub hunks: Vec<Hunk>,
    /// Pre-computed styled spans per aligned row, per side (left, right).
    /// Indexed by row index. Empty vec for padding rows.
    pub left_styled: StyledRows,
    pub right_styled: StyledRows,
    /// De-duplicated styles referenced by `left_styled`/`right_styled`.
    pub styles: Vec<SpanStyle>,
    /// If set, this file was too large for full diff computation.
    pub too_large_message: Option<String>,
    /// Whether this file is binary (non-UTF-8 content).
    pub binary: bool,
    /// Whether computing this file's diff panicked.
    pub failed: bool,
    /// Fold state for collapsing unchanged regions.
    pub fold_state: FoldState,
}

impl FileDiffData {
    /// Find the data-row index for a given 1-based line number on the new (right) side.
    /// Falls back to old (left) side if the file has no new lines (e.g., deleted file).
    /// Returns None if the line number is out of range.
    pub fn line_to_data_row(&self, line: usize) -> Option<usize> {
        if line == 0 {
            return None;
        }
        let line_idx = line - 1; // Convert to 0-based

        // Prefer new-side (right_line).
        if !self.new_lines.is_empty() {
            return self.aligned_rows.iter().position(|row| match row {
                AlignedRow::Both { right_line, .. } | AlignedRow::RightOnly { right_line } => {
                    *right_line == line_idx
                }
                AlignedRow::LeftOnly { .. } => false,
            });
        }
        // Fallback to old-side (left_line) for deleted files.
        self.aligned_rows.iter().position(|row| match row {
            AlignedRow::Both { left_line, .. } | AlignedRow::LeftOnly { left_line } => {
                *left_line == line_idx
            }
            AlignedRow::RightOnly { .. } => false,
        })
    }

    /// Inverse of [`Self::line_to_data_row`]: the 1-based new-side line number at
    /// `data_row`, scanning forward when that row has no new-side line (a deletion).
    /// Returns None if no new-side line exists at or after `data_row`.
    pub fn data_row_to_line(&self, data_row: usize) -> Option<usize> {
        self.aligned_rows
            .get(data_row..)?
            .iter()
            .find_map(|row| match row {
                AlignedRow::Both { right_line, .. } | AlignedRow::RightOnly { right_line } => {
                    Some(*right_line + 1)
                }
                AlignedRow::LeftOnly { .. } => None,
            })
    }

    /// Create a placeholder for files that exceed the size limit.
    pub fn too_large_placeholder(
        msg: &str,
        fold_ctx: usize,
        fold_exp: usize,
        fold_rh: usize,
    ) -> Self {
        Self {
            old_lines: Arc::new(LineIndex::empty()),
            new_lines: Arc::new(LineIndex::empty()),
            aligned_rows: Arc::new(vec![]),
            hunks: vec![],
            left_styled: StyledRows::default(),
            right_styled: StyledRows::default(),
            styles: vec![],
            too_large_message: Some(msg.to_string()),
            binary: false,
            failed: false,
            fold_state: FoldState::new(&[], &[], fold_ctx, fold_exp, fold_rh),
        }
    }

    pub fn failed_placeholder(fold_ctx: usize, fold_exp: usize, fold_rh: usize) -> Self {
        Self {
            old_lines: Arc::new(LineIndex::empty()),
            new_lines: Arc::new(LineIndex::empty()),
            aligned_rows: Arc::new(vec![]),
            hunks: vec![],
            left_styled: StyledRows::default(),
            right_styled: StyledRows::default(),
            styles: vec![],
            too_large_message: None,
            binary: false,
            failed: true,
            fold_state: FoldState::new(&[], &[], fold_ctx, fold_exp, fold_rh),
        }
    }

    pub fn binary_placeholder(fold_ctx: usize, fold_exp: usize, fold_rh: usize) -> Self {
        Self {
            old_lines: Arc::new(LineIndex::empty()),
            new_lines: Arc::new(LineIndex::empty()),
            aligned_rows: Arc::new(vec![]),
            hunks: vec![],
            left_styled: StyledRows::default(),
            right_styled: StyledRows::default(),
            styles: vec![],
            too_large_message: None,
            binary: true,
            failed: false,
            fold_state: FoldState::new(&[], &[], fold_ctx, fold_exp, fold_rh),
        }
    }
}

/// Read a file as a string, returning `None` if the file is binary (contains null bytes).
fn read_text_file(path: &Path) -> Option<String> {
    match fs::read(path) {
        Ok(bytes) => {
            // Check the first 8 KiB for null bytes (same heuristic as git).
            let check_len = bytes.len().min(8192);
            if bytes[..check_len].contains(&0) {
                return None; // binary
            }
            String::from_utf8(bytes).ok()
        }
        Err(e) => {
            eprintln!("warning: failed to read {}: {e}", path.display());
            Some(String::new())
        }
    }
}

/// Both sides of a file pair, read and line-diffed. The raw input to
/// [`file_diff_data`], which turns it into the rendered [`FileDiffData`].
pub struct PairDiff {
    /// `None` when the diff was skipped (binary, or line count over `max_lines`);
    /// `diff` is empty in that case.
    pub stat: Option<DiffStat>,
    /// Indexed here, on the worker that already holds the content, so the
    /// `max_diff_lines` guard reads `len()` instead of rescanning every file
    /// serially on the UI thread.
    pub old_lines: LineIndex,
    pub new_lines: LineIndex,
    pub diff: LineDiff,
    /// Either side was non-UTF-8 or contained null bytes.
    pub binary: bool,
}

/// Read both sides of a pair and compute their line diff and stats.
/// With `max_lines > 0`, pairs over the limit skip the diff entirely — they
/// only ever render a too-large placeholder, so diffing them would buy the
/// stat badge at an unbounded pre-window cost. Pass 0 to always diff.
pub fn read_and_diff(pair: &FilePair, max_lines: usize) -> PairDiff {
    let old_result = pair.left_path.as_ref().map(|p| read_text_file(p));
    let new_result = pair.right_path.as_ref().map(|p| read_text_file(p));

    // If either side is binary, flag the whole pair as binary.
    let binary = matches!(old_result, Some(None)) || matches!(new_result, Some(None));

    let old_lines = LineIndex::new(old_result.flatten().unwrap_or_default());
    let new_lines = LineIndex::new(new_result.flatten().unwrap_or_default());

    let over_limit = max_lines > 0 && (old_lines.len() > max_lines || new_lines.len() > max_lines);
    let (diff, stat) = if binary || over_limit {
        (LineDiff::default(), None)
    } else {
        let diff = diff_lines(old_lines.content(), new_lines.content());
        let stat = diff_stat(&diff.ops);
        (diff, Some(stat))
    };
    PairDiff {
        stat,
        old_lines,
        new_lines,
        diff,
        binary,
    }
}

impl PairDiff {
    /// Rendered as a placeholder rather than a diff: binary, or over the size limit.
    pub fn is_placeholder(&self) -> bool {
        self.binary || self.stat.is_none()
    }
}

/// What the diff view shows for a pair whose diff computation panicked.
pub fn failed_diff_data(settings: &crate::domain::settings::Settings) -> FileDiffData {
    let b = &settings.behavior;
    FileDiffData::failed_placeholder(b.fold_context, b.fold_expand_step, b.fold_row_height)
}

/// What the diff view shows for a read pair: a binary or too-large
/// placeholder, or the full diff.
pub fn file_diff_data(
    pair: &FilePair,
    read: PairDiff,
    highlighter: &Highlighter,
    settings: &crate::domain::settings::Settings,
) -> FileDiffData {
    let b = &settings.behavior;
    let (fold_ctx, fold_exp, fold_rh) = (b.fold_context, b.fold_expand_step, b.fold_row_height);
    if read.binary {
        return FileDiffData::binary_placeholder(fold_ctx, fold_exp, fold_rh);
    }
    if read.stat.is_none() {
        let msg = format!(
            "File too large for diff ({} / {} lines, limit {})",
            read.old_lines.len(),
            read.new_lines.len(),
            b.max_diff_lines,
        );
        return FileDiffData::too_large_placeholder(&msg, fold_ctx, fold_exp, fold_rh);
    }
    let filename = pair.relative_path.to_string_lossy();
    let old_filename = pair
        .old_relative_path
        .as_ref()
        .map_or_else(|| filename.clone(), |p| p.to_string_lossy());
    compose_diff_data(
        read.old_lines,
        read.new_lines,
        &read.diff,
        &filename,
        &old_filename,
        highlighter,
        settings,
    )
}

/// Build the full rendered diff (rows, hunks, highlighting, inline spans) for
/// a pair of texts and their line diff.
pub fn compose_diff_data(
    old_lines: LineIndex,
    new_lines: LineIndex,
    diff: &LineDiff,
    filename: &str,
    old_filename: &str,
    highlighter: &Highlighter,
    settings: &crate::domain::settings::Settings,
) -> FileDiffData {
    let colors = &settings.colors;
    let diff_bg_colors = DiffBgColors {
        added: colors.bg_added.to_rgba(),
        removed: colors.bg_removed.to_rgba(),
    };
    let inline_old_bg = colors.bg_inline_removed.to_rgba();
    let inline_new_bg = colors.bg_inline_added.to_rgba();
    let fold_ctx = settings.behavior.fold_context;
    let fold_exp = settings.behavior.fold_expand_step;
    let fold_rh = settings.behavior.fold_row_height;
    let (old_content, new_content) = (old_lines.content(), new_lines.content());
    let aligned_rows = build_aligned_rows(&diff.ops);
    let hunks = extract_hunks(&aligned_rows, HUNK_CONTEXT);

    let (old_highlight, new_highlight) = highlighter.highlight_pair(
        old_content,
        new_content,
        old_filename,
        filename,
        leading_equal_lines(&diff.ops),
    );

    let default_fg = highlighter.default_fg();

    // Pre-compute styled spans for all aligned rows.
    let mut interner = StyleInterner::default();
    let mut left_styled = StyledRows::with_row_capacity(aligned_rows.len());
    let mut right_styled = StyledRows::with_row_capacity(aligned_rows.len());

    for row in &aligned_rows {
        match row {
            AlignedRow::Both {
                left_line,
                right_line,
                modified,
            } => {
                let old_text = old_lines.line(*left_line);
                let new_text = new_lines.line(*right_line);
                // Word-level spans for a changed pair; both sides below use them.
                let inline = modified.then(|| diff_inline(old_text, new_text));

                // Left side.
                let old_syntax = old_highlight
                    .lines
                    .get(*left_line)
                    .map_or(&[] as &[_], std::vec::Vec::as_slice);
                let diff_bg_l = if *modified {
                    DiffBg::ModifiedOld
                } else {
                    DiffBg::None
                };
                let mut styled_l = compose_line(
                    old_syntax,
                    diff_bg_l,
                    old_text.len(),
                    default_fg,
                    diff_bg_colors,
                );
                if let Some((deleted, _)) = inline.as_ref() {
                    apply_inline_highlights_inplace(&mut styled_l, deleted, inline_old_bg);
                }
                left_styled.push_row(&styled_l, &mut interner);

                // Right side.
                let new_syntax = new_highlight
                    .lines
                    .get(*right_line)
                    .map_or(&[] as &[_], std::vec::Vec::as_slice);
                let diff_bg_r = if *modified {
                    DiffBg::ModifiedNew
                } else {
                    DiffBg::None
                };
                let mut styled_r = compose_line(
                    new_syntax,
                    diff_bg_r,
                    new_text.len(),
                    default_fg,
                    diff_bg_colors,
                );
                if let Some((_, inserted)) = inline.as_ref() {
                    apply_inline_highlights_inplace(&mut styled_r, inserted, inline_new_bg);
                }
                right_styled.push_row(&styled_r, &mut interner);
            }
            AlignedRow::LeftOnly { left_line } => {
                let old_text = old_lines.line(*left_line);
                let old_syntax = old_highlight
                    .lines
                    .get(*left_line)
                    .map_or(&[] as &[_], std::vec::Vec::as_slice);
                left_styled.push_row(
                    &compose_line(
                        old_syntax,
                        DiffBg::Removed,
                        old_text.len(),
                        default_fg,
                        diff_bg_colors,
                    ),
                    &mut interner,
                );
                right_styled.push_row(&[], &mut interner);
            }
            AlignedRow::RightOnly { right_line } => {
                let new_text = new_lines.line(*right_line);
                let new_syntax = new_highlight
                    .lines
                    .get(*right_line)
                    .map_or(&[] as &[_], std::vec::Vec::as_slice);
                left_styled.push_row(&[], &mut interner);
                right_styled.push_row(
                    &compose_line(
                        new_syntax,
                        DiffBg::Added,
                        new_text.len(),
                        default_fg,
                        diff_bg_colors,
                    ),
                    &mut interner,
                );
            }
        }
    }

    let fold_state = FoldState::new(&aligned_rows, &hunks, fold_ctx, fold_exp, fold_rh);

    FileDiffData {
        old_lines: Arc::new(old_lines),
        new_lines: Arc::new(new_lines),
        aligned_rows: Arc::new(aligned_rows),
        hunks,
        left_styled,
        right_styled,
        styles: interner.finish(),
        too_large_message: None,
        binary: false,
        failed: false,
        fold_state,
    }
}

/// Apply inline diff highlights in-place, splitting spans at highlight boundaries.
fn apply_inline_highlights_inplace(
    styled: &mut Vec<StyledSpan>,
    highlight_ranges: &[std::ops::Range<usize>],
    highlight_bg: [u8; 4],
) {
    if highlight_ranges.is_empty() {
        return;
    }

    let mut result = Vec::with_capacity(styled.len() + highlight_ranges.len());
    for span in styled.drain(..) {
        let mut remaining_start = span.range.start;
        let remaining_end = span.range.end;

        for hr in highlight_ranges {
            if hr.end <= remaining_start || hr.start >= remaining_end {
                continue;
            }
            if remaining_start < hr.start {
                result.push(StyledSpan {
                    range: remaining_start..hr.start,
                    ..span.clone()
                });
                remaining_start = hr.start;
            }
            let hl_end = hr.end.min(remaining_end);
            result.push(StyledSpan {
                range: remaining_start..hl_end,
                fg: span.fg,
                bg: highlight_bg,
                bold: span.bold,
                italic: span.italic,
            });
            remaining_start = hl_end;
        }

        if remaining_start < remaining_end {
            result.push(StyledSpan {
                range: remaining_start..remaining_end,
                ..span
            });
        }
    }

    *styled = result;
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// Diff data with every row treated as changed, so nothing is folded and
    /// view rows map 1:1 to data rows.
    pub(crate) fn make_diff_data(rows: Vec<AlignedRow>) -> FileDiffData {
        let n = rows.len();
        make_diff_data_with_hunks(rows, vec![Hunk { row_range: 0..n }])
    }

    pub(crate) fn make_diff_data_with_hunks(
        rows: Vec<AlignedRow>,
        hunks: Vec<Hunk>,
    ) -> FileDiffData {
        FileDiffData {
            old_lines: Arc::new(LineIndex::empty()),
            new_lines: Arc::new(LineIndex::empty()),
            fold_state: FoldState::new(&rows, &hunks, 3, 20, 2),
            aligned_rows: Arc::new(rows),
            hunks,
            left_styled: crate::highlight::StyledRows::default(),
            right_styled: crate::highlight::StyledRows::default(),
            styles: Vec::new(),
            too_large_message: None,
            binary: false,
            failed: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::make_diff_data;
    use super::*;

    // ── data_row_to_line ─────────────────────────────────────────────

    #[test]
    fn data_row_to_line_both_and_right_only() {
        let data = make_diff_data(vec![
            AlignedRow::Both {
                left_line: 0,
                right_line: 0,
                modified: false,
            },
            AlignedRow::RightOnly { right_line: 1 },
        ]);
        assert_eq!(data.data_row_to_line(0), Some(1));
        assert_eq!(data.data_row_to_line(1), Some(2));
    }

    #[test]
    fn data_row_to_line_scans_past_deletions() {
        let data = make_diff_data(vec![
            AlignedRow::LeftOnly { left_line: 0 },
            AlignedRow::LeftOnly { left_line: 1 },
            AlignedRow::Both {
                left_line: 2,
                right_line: 0,
                modified: false,
            },
        ]);
        assert_eq!(data.data_row_to_line(0), Some(1));
    }

    #[test]
    fn data_row_to_line_none_when_only_deletions_remain() {
        let data = make_diff_data(vec![
            AlignedRow::Both {
                left_line: 0,
                right_line: 0,
                modified: false,
            },
            AlignedRow::LeftOnly { left_line: 1 },
        ]);
        assert_eq!(data.data_row_to_line(1), None);
    }

    #[test]
    fn data_row_to_line_none_out_of_range() {
        assert_eq!(make_diff_data(vec![]).data_row_to_line(0), None);
        let data = make_diff_data(vec![AlignedRow::RightOnly { right_line: 0 }]);
        assert_eq!(data.data_row_to_line(5), None);
    }

    #[test]
    fn data_row_to_line_round_trips_with_line_to_data_row() {
        let rows = vec![
            AlignedRow::Both {
                left_line: 0,
                right_line: 0,
                modified: false,
            },
            AlignedRow::LeftOnly { left_line: 1 },
            AlignedRow::RightOnly { right_line: 1 },
            AlignedRow::Both {
                left_line: 2,
                right_line: 2,
                modified: true,
            },
        ];
        let mut data = make_diff_data(rows);
        data.new_lines = Arc::new(LineIndex::new("a\nb\nc".to_string()));
        for line in 1..=3 {
            let row = data
                .line_to_data_row(line)
                .expect("line is within the new-side range");
            assert_eq!(data.data_row_to_line(row), Some(line));
        }
    }

    // ── LineIndex tests ──────────────────────────────────────────────

    #[test]
    fn line_index_basic() {
        let idx = LineIndex::new("hello\nworld\nfoo".to_string());
        assert_eq!(idx.len(), 3);
        assert_eq!(idx.line(0), "hello");
        assert_eq!(idx.line(1), "world");
        assert_eq!(idx.line(2), "foo");
        assert_eq!(idx.get(3), None);
        assert_eq!(idx.line(3), "");
    }

    #[test]
    fn line_index_trailing_newline() {
        let idx = LineIndex::new("a\nb\n".to_string());
        assert_eq!(idx.len(), 2);
        assert_eq!(idx.line(0), "a");
        assert_eq!(idx.line(1), "b");
    }

    #[test]
    fn line_index_single_line() {
        let idx = LineIndex::new("only line".to_string());
        assert_eq!(idx.len(), 1);
        assert_eq!(idx.line(0), "only line");
    }

    #[test]
    fn line_index_single_line_trailing_newline() {
        let idx = LineIndex::new("only line\n".to_string());
        assert_eq!(idx.len(), 1);
        assert_eq!(idx.line(0), "only line");
    }

    #[test]
    fn line_index_empty() {
        let idx = LineIndex::new(String::new());
        assert_eq!(idx.len(), 0);
        assert!(idx.is_empty());
        assert_eq!(idx.line(0), "");
    }

    #[test]
    fn line_index_empty_lines() {
        let idx = LineIndex::new("\n\n".to_string());
        assert_eq!(idx.len(), 2);
        assert_eq!(idx.line(0), "");
        assert_eq!(idx.line(1), "");
    }

    #[test]
    fn line_index_matches_str_lines() {
        // Everything that styles a line measures it with `str::lines`, while
        // rendering and search read it back through `LineIndex`. The two must
        // agree byte for byte or spans stop lining up with the text they cover.
        let cases = [
            "first\nsecond\nthird\nfourth",
            "first\nsecond\nthird\n",
            // CRLF: the \r belongs to the terminator, not the line.
            "first\r\nsecond\r\n",
            "first\r\nsecond\r\nthird",
            // A \r that ends the content with no newline after it is content,
            // and `str::lines` keeps it. Shortening it here would leave the
            // final span reaching past the end of the line and panic the
            // layout builder.
            "first\r\nsecond\r",
            "solo\r",
            // Blank CRLF lines, and mixed endings in one file.
            "\r\n\r\n",
            "unix\ndos\r\nunix\n",
            // Degenerate inputs.
            "",
            "\n",
            "\r",
        ];
        for content in cases {
            let idx = LineIndex::new((*content).to_string());
            let expected: Vec<&str> = content.lines().collect();
            assert_eq!(idx.len(), expected.len(), "line count for {content:?}");
            for (i, exp) in expected.iter().enumerate() {
                assert_eq!(idx.line(i), *exp, "line {i} of {content:?}");
            }
        }
    }
}
