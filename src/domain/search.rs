use crate::domain::file_diff::{FileDiffData, LineIndex};
use crate::domain::hunk::AlignedRow;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

/// Which side of the diff a search match is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MatchSide {
    Left,
    Right,
}

/// A match within one file's diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineMatch {
    /// Index into the file's `aligned_rows`.
    pub data_row: usize,
    pub side: MatchSide,
    /// Byte range within the line text.
    pub range: Range<usize>,
}

/// Where a match lives, for navigating to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchLocation {
    pub file_index: usize,
    pub data_row: usize,
}

/// A result line as the search sidebar shows it.
#[derive(Debug, PartialEq, Eq)]
pub struct ResultLine<'a> {
    /// 1-based line number.
    pub line_num: usize,
    pub text: &'a str,
    /// Byte range of the match within `text`.
    pub range: Range<usize>,
}

/// One file's matches, with the diff snapshot they were computed on.
pub struct FileMatches {
    file_index: usize,
    source: SearchableFileData,
    /// Sorted by `(data_row, side, range.start)`.
    matches: Vec<LineMatch>,
}

impl FileMatches {
    /// Search `source`, the diff of `file_index`, for `query`.
    pub fn search(file_index: usize, source: SearchableFileData, query: &str) -> Self {
        let mut matches = compute_file_matches(&source, query);
        // Results live until the next search; don't keep the growth slack.
        matches.shrink_to_fit();
        Self {
            file_index,
            source,
            matches,
        }
    }

    fn line(&self, i: usize) -> Option<ResultLine<'_>> {
        let m = self.matches.get(i)?;
        let (line_num, text) = self.source.line(m.data_row, m.side)?;
        Some(ResultLine {
            line_num,
            text,
            range: m.range.clone(),
        })
    }
}

/// Every match of one search, grouped by file in file order, and numbered
/// across files.
pub struct SearchResults {
    /// Sorted by `file_index`, none empty.
    files: Vec<FileMatches>,
    /// Global index of each file's first match, then the total.
    starts: Vec<usize>,
}

impl SearchResults {
    /// Collect per-file searches, in any order, into results.
    pub fn new(mut files: Vec<FileMatches>) -> Self {
        files.sort_unstable_by_key(|f| f.file_index);
        Self::numbered(files)
    }

    /// Drop empty files and number the rest's matches consecutively.
    fn numbered(mut files: Vec<FileMatches>) -> Self {
        files.retain(|f| !f.matches.is_empty());
        let starts = std::iter::once(0)
            .chain(files.iter().scan(0, |total, f| {
                *total += f.matches.len();
                Some(*total)
            }))
            .collect();
        Self { files, starts }
    }

    /// Each file's matches, in order.
    pub fn groups(&self) -> impl Iterator<Item = Group<'_>> {
        (0..self.files.len()).map(|i| self.group_at(i))
    }

    fn group_at(&self, i: usize) -> Group<'_> {
        Group {
            file: &self.files[i],
            indices: self.starts[i]..self.starts[i + 1],
        }
    }

    pub fn len(&self) -> usize {
        self.starts[self.files.len()]
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    fn group(&self, file_index: usize) -> Option<Group<'_>> {
        let i = self
            .files
            .binary_search_by_key(&file_index, |f| f.file_index)
            .ok()?;
        Some(self.group_at(i))
    }

    /// The group holding global match `idx`.
    fn locate(&self, idx: usize) -> Option<Group<'_>> {
        if idx >= self.len() {
            return None;
        }
        Some(self.group_at(self.starts.partition_point(|&s| s <= idx) - 1))
    }

    fn location(&self, idx: usize) -> Option<MatchLocation> {
        let g = self.locate(idx)?;
        Some(MatchLocation {
            file_index: g.file.file_index,
            data_row: g.file.matches[idx - g.indices.start].data_row,
        })
    }

    /// Drop the files `forget` names. `idx` is a global match index; returns
    /// where it lands: the same match if kept, else the next kept one.
    fn forget(&mut self, forget: impl Fn(usize) -> bool, idx: usize) -> usize {
        let kept_before: usize = self
            .groups()
            .filter(|g| !forget(g.file_index()))
            .map(|g| idx.clamp(g.indices.start, g.indices.end) - g.indices.start)
            .sum();
        let files = std::mem::take(&mut self.files);
        *self = Self::numbered(
            files
                .into_iter()
                .filter(|f| !forget(f.file_index))
                .collect(),
        );
        kept_before
    }
}

impl Default for SearchResults {
    fn default() -> Self {
        Self::numbered(Vec::new())
    }
}

/// One file's matches within a search's results.
#[derive(Clone)]
pub struct Group<'a> {
    file: &'a FileMatches,
    /// Global indices of the file's matches.
    indices: Range<usize>,
}

impl<'a> Group<'a> {
    pub fn file_index(&self) -> usize {
        self.file.file_index
    }

    pub fn len(&self) -> usize {
        self.indices.len()
    }

    /// Global index of the file's first match.
    pub fn first_index(&self) -> usize {
        self.indices.start
    }

    /// Each match's global index with its result line, which reads the text
    /// only when asked.
    pub fn entries(&self) -> impl Iterator<Item = (usize, Entry<'a>)> + use<'a> {
        let file = self.file;
        self.indices
            .clone()
            .enumerate()
            .map(move |(i, idx)| (idx, Entry { file, i }))
    }
}

/// A match in a [`Group`].
#[derive(Clone, Copy)]
pub struct Entry<'a> {
    file: &'a FileMatches,
    i: usize,
}

impl<'a> Entry<'a> {
    /// The match's line, read from the text it was found in.
    pub fn line(self) -> Option<ResultLine<'a>> {
        self.file.line(self.i)
    }
}

/// How long to wait after a query edit before searching.
const QUERY_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(200);
/// Minimum spacing between the re-searches triggered by files finishing their diff.
/// Each pass covers the whole corpus, so coalescing arrivals costs only staleness.
const CORPUS_THROTTLE: std::time::Duration = std::time::Duration::from_millis(250);

/// Search state, owned by `AppState`.
#[derive(Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct SearchState {
    /// Whether the search sidebar is visible.
    pub open: bool,
    /// Whether the sidebar was hidden before search was opened.
    /// Used to restore sidebar visibility when search closes.
    pub sidebar_was_hidden: bool,
    /// Whether the search input needs focus on the next frame.
    pub needs_focus: bool,
    /// Current query string (preserved across open/close).
    pub query: String,
    results: SearchResults,
    /// Global index of the focused match; 0 when there are none.
    current: usize,
    /// Deadline at which a background search should be dispatched. Armed by query
    /// edits (debounce) and by newly loaded files (throttle), drained by
    /// `AppState::poll_background`.
    pub pending_dispatch_at: Option<std::time::Instant>,
    /// Whether a background search is currently in flight.
    pub searching: bool,
    /// Set of file indices whose search result groups are collapsed in the sidebar.
    pub collapsed_groups: HashSet<usize>,
    /// When true, the search panel should scroll the current match into view.
    /// Set by match navigation (Ctrl+Up/Down), consumed by the panel renderer.
    pub scroll_to_current: bool,
}

impl SearchState {
    /// Clear all search results.
    pub fn clear_results(&mut self) {
        self.results = SearchResults::default();
        self.current = 0;
        self.scroll_to_current = false;
    }

    /// Apply results computed by the background search worker, minus the
    /// files `excluded` names: they may have been excluded since dispatch.
    /// Ignores results if the query has changed since dispatch.
    pub fn apply_background_results(
        &mut self,
        query: &str,
        results: SearchResults,
        excluded: impl Fn(usize) -> bool,
    ) {
        self.searching = false;
        if query != self.query {
            return; // stale results, query changed since dispatch
        }
        self.results = results;
        self.forget_files(excluded);
    }

    /// Drop the matches of files `forget` names, keeping focus on the current
    /// match or else the one after it.
    pub fn forget_files(&mut self, forget: impl Fn(usize) -> bool) {
        let current = self.results.forget(forget, self.current);
        self.focus(current);
    }

    /// Focus global match `idx`, wrapping to the first past the end.
    fn focus(&mut self, idx: usize) {
        self.current = if idx < self.results.len() { idx } else { 0 };
    }

    /// Arm the dispatch deadline after a query edit, superseding any pending one.
    pub fn mark_query_changed(&mut self) {
        self.pending_dispatch_at = Some(std::time::Instant::now() + QUERY_DEBOUNCE);
    }

    /// Arm the dispatch deadline because newly loaded files are not covered by the
    /// current results. Leaves an already-armed deadline alone — a steady stream of
    /// arrivals must not keep pushing the dispatch out of reach.
    pub fn mark_corpus_grown(&mut self) {
        if self.pending_dispatch_at.is_none() {
            self.pending_dispatch_at = Some(std::time::Instant::now() + CORPUS_THROTTLE);
        }
    }

    /// Whether a search is in progress (dispatch pending or background worker running).
    pub fn is_searching(&self) -> bool {
        self.pending_dispatch_at.is_some() || self.searching
    }

    /// Focus the next match, wrapping around.
    pub fn next_match(&mut self) -> Option<MatchLocation> {
        if !self.has_matches() {
            return None;
        }
        self.focus(self.current + 1);
        self.scroll_to_current = true;
        self.current()
    }

    /// Focus the previous match, wrapping around.
    pub fn prev_match(&mut self) -> Option<MatchLocation> {
        let len = self.results.len();
        if len == 0 {
            return None;
        }
        self.current = self.current.checked_sub(1).unwrap_or(len - 1);
        self.scroll_to_current = true;
        self.current()
    }

    /// Focus the match at global index `idx`.
    pub fn select(&mut self, idx: usize) -> Option<MatchLocation> {
        let location = self.results.location(idx)?;
        self.current = idx;
        Some(location)
    }

    /// The focused match, if any.
    pub fn current(&self) -> Option<MatchLocation> {
        self.results.location(self.current)
    }

    /// Global index of the focused match.
    pub fn current_index(&self) -> Option<usize> {
        self.has_matches().then_some(self.current)
    }

    pub fn total_matches(&self) -> usize {
        self.results.len()
    }

    pub fn has_matches(&self) -> bool {
        !self.results.is_empty()
    }

    pub fn results(&self) -> &SearchResults {
        &self.results
    }

    /// Matches to paint over `data`, the diff of `file_index`. Empty unless
    /// they were computed on this very `data`, so their ranges fit its text.
    pub fn highlights_for(&self, file_index: usize, data: &FileDiffData) -> Highlights<'_> {
        let Some(g) = self
            .results
            .group(file_index)
            .filter(|g| g.file.source.is_snapshot_of(data))
        else {
            return Highlights::default();
        };
        Highlights {
            matches: &g.file.matches,
            current: g
                .indices
                .contains(&self.current)
                .then(|| self.current - g.indices.start),
        }
    }
}

/// Matches as the diff view paints them: a file's, or one row's.
#[derive(Default, Clone, Copy)]
pub struct Highlights<'a> {
    matches: &'a [LineMatch],
    /// Index into `matches` of the focused match.
    current: Option<usize>,
}

impl<'a> Highlights<'a> {
    /// The matches on `data_row`, both sides.
    pub fn row(self, data_row: usize) -> Highlights<'a> {
        let start = self.matches.partition_point(|m| m.data_row < data_row);
        let end = start + self.matches[start..].partition_point(|m| m.data_row == data_row);
        Highlights {
            matches: &self.matches[start..end],
            current: self
                .current
                .and_then(|c| c.checked_sub(start))
                .filter(|&c| c < end - start),
        }
    }

    /// Each match with whether it is the focused one.
    pub fn iter(self) -> impl Iterator<Item = (&'a LineMatch, bool)> {
        self.matches
            .iter()
            .enumerate()
            .map(move |(i, m)| (m, self.current == Some(i)))
    }
}

/// The diff data search reads, shared with the `FileDiffData` it came from.
#[derive(Clone)]
pub struct SearchableFileData {
    aligned_rows: Arc<Vec<AlignedRow>>,
    old_lines: Arc<LineIndex>,
    new_lines: Arc<LineIndex>,
    skip: bool,
}

impl SearchableFileData {
    /// Snapshot a file for background searching. Content and rows are
    /// Arc-shared with `FileDiffData`, so this is refcount bumps, not copies.
    pub fn from_diff_data(data: &FileDiffData) -> Self {
        Self {
            aligned_rows: Arc::clone(&data.aligned_rows),
            old_lines: Arc::clone(&data.old_lines),
            new_lines: Arc::clone(&data.new_lines),
            skip: data.placeholder.is_some(),
        }
    }

    fn is_snapshot_of(&self, data: &FileDiffData) -> bool {
        Arc::ptr_eq(&self.aligned_rows, &data.aligned_rows)
            && Arc::ptr_eq(&self.old_lines, &data.old_lines)
            && Arc::ptr_eq(&self.new_lines, &data.new_lines)
    }

    /// The 1-based line number and text on `side` of `data_row`, if that side
    /// has a line.
    fn line(&self, data_row: usize, side: MatchSide) -> Option<(usize, &str)> {
        let (lines, line) = match (side, self.aligned_rows.get(data_row)?) {
            (
                MatchSide::Left,
                AlignedRow::Both { left_line, .. } | AlignedRow::LeftOnly { left_line },
            ) => (&self.old_lines, *left_line),
            (
                MatchSide::Right,
                AlignedRow::Both { right_line, .. } | AlignedRow::RightOnly { right_line },
            ) => (&self.new_lines, *right_line),
            _ => return None,
        };
        Some((line + 1, lines.line(line)))
    }
}

/// Compute all search matches for a single file, in `LineMatch` order.
fn compute_file_matches(data: &SearchableFileData, query: &str) -> Vec<LineMatch> {
    if query.is_empty() || data.skip {
        return Vec::new();
    }

    let query_lower: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    // All-ASCII queries take a byte-window fast path on ASCII lines.
    let query_ascii: Option<Vec<u8>> = query_lower
        .iter()
        .all(char::is_ascii)
        .then(|| query_lower.iter().map(|&c| c as u8).collect());
    let query = PreparedQuery {
        lower: &query_lower,
        ascii: query_ascii.as_deref(),
    };
    let mut scratch = LineScratch::default();
    let mut matches = Vec::new();

    for data_row in 0..data.aligned_rows.len() {
        for side in [MatchSide::Left, MatchSide::Right] {
            if let Some((_, text)) = data.line(data_row, side) {
                find_in_line(text, query, &mut scratch, |range| {
                    matches.push(LineMatch {
                        data_row,
                        side,
                        range,
                    });
                });
            }
        }
    }

    matches
}

/// A lowercased query, with a byte form when it is all-ASCII.
#[derive(Clone, Copy)]
struct PreparedQuery<'a> {
    lower: &'a [char],
    ascii: Option<&'a [u8]>,
}

/// Reusable buffers for the char-based fallback path, avoiding per-line
/// allocations when searching non-ASCII content.
#[derive(Default)]
struct LineScratch {
    chars: Vec<(usize, char)>,
    lower: Vec<char>,
}

/// Case-insensitive substring search, emitting each match's byte range.
///
/// ASCII lines with ASCII queries are matched on byte windows without any
/// allocation; ASCII bytes never occur inside multi-byte UTF-8 sequences, so
/// the resulting offsets are valid char boundaries. Everything else falls
/// back to char-based iteration, which produces correct byte ranges even for
/// multi-byte UTF-8 characters.
fn find_in_line(
    line: &str,
    query: PreparedQuery<'_>,
    scratch: &mut LineScratch,
    mut emit: impl FnMut(Range<usize>),
) {
    let query_lower = query.lower;
    if query_lower.is_empty() {
        return;
    }

    if let Some(q) = query.ascii
        && line.is_ascii()
    {
        let bytes = line.as_bytes();
        if bytes.len() < q.len() {
            return;
        }
        for i in 0..=bytes.len() - q.len() {
            if bytes[i..i + q.len()].eq_ignore_ascii_case(q) {
                emit(i..i + q.len());
            }
        }
        return;
    }

    scratch.chars.clear();
    scratch.chars.extend(line.char_indices());
    if scratch.chars.len() < query_lower.len() {
        return;
    }

    scratch.lower.clear();
    scratch.lower.extend(scratch.chars.iter().map(|&(_, c)| {
        let mut lower = c.to_lowercase();
        // For most characters, to_lowercase yields exactly one char.
        // For the rare multi-char case (e.g., 'İ' -> 'i̇'), take just the first.
        lower.next().unwrap_or(c)
    }));

    let line_chars = &scratch.chars;
    let line_lower = &scratch.lower;
    let end = line_chars.len() - query_lower.len() + 1;

    for i in 0..end {
        if line_lower[i..i + query_lower.len()] == *query_lower {
            let byte_start = line_chars[i].0;
            let byte_end = if i + query_lower.len() < line_chars.len() {
                line_chars[i + query_lower.len()].0
            } else {
                line.len()
            };
            emit(byte_start..byte_end);
        }
    }
}

/// Convert a byte offset in a string to a char offset.
/// Used for `Galley::pos_from_cursor` which takes `CCursor` (char-based).
pub fn byte_offset_to_char_offset(s: &str, byte_offset: usize) -> usize {
    s[..byte_offset].chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::file_diff::{FileDiffData, LineIndex};
    use crate::domain::fold::FoldState;
    use crate::domain::hunk::AlignedRow;
    use std::collections::HashMap;

    #[allow(clippy::needless_pass_by_value)]
    fn make_diff_data(old: Vec<&str>, new: Vec<&str>, rows: Vec<AlignedRow>) -> FileDiffData {
        FileDiffData {
            old_lines: Arc::new(LineIndex::new(old.join("\n"))),
            new_lines: Arc::new(LineIndex::new(new.join("\n"))),
            fold_state: FoldState::new(&rows, &[], 3, 20, 2),
            aligned_rows: Arc::new(rows),
            hunks: Vec::new(),
            left_styled: crate::highlight::StyledRows::default(),
            right_styled: crate::highlight::StyledRows::default(),
            styles: Vec::new(),
            placeholder: None,
        }
    }

    fn both(line: usize) -> AlignedRow {
        AlignedRow::Both {
            left_line: line,
            right_line: line,
            modified: false,
        }
    }

    /// A file whose every line, on both sides, is `lines`.
    fn same_both_sides(lines: &[&str]) -> FileDiffData {
        make_diff_data(
            lines.to_vec(),
            lines.to_vec(),
            (0..lines.len()).map(both).collect(),
        )
    }

    fn matches_in(data: &FileDiffData, query: &str) -> Vec<LineMatch> {
        compute_file_matches(&SearchableFileData::from_diff_data(data), query)
    }

    /// Search every cached file and apply the results, as the background worker
    /// and `poll_background` do in production.
    fn search_corpus(state: &mut SearchState, diff_cache: &HashMap<usize, FileDiffData>) {
        let query = state.query.clone();
        let files = diff_cache
            .iter()
            .map(|(&idx, data)| {
                FileMatches::search(idx, SearchableFileData::from_diff_data(data), &query)
            })
            .collect();
        state.apply_background_results(&query, SearchResults::new(files), |_| false);
    }

    fn searched(query: &str, diff_cache: &HashMap<usize, FileDiffData>) -> SearchState {
        let mut state = SearchState {
            query: query.into(),
            ..SearchState::default()
        };
        search_corpus(&mut state, diff_cache);
        state
    }

    /// Each group's file and global match indices.
    fn groups(results: &SearchResults) -> Vec<(usize, Range<usize>)> {
        results
            .groups()
            .map(|g| {
                let indices: Vec<_> = g.entries().map(|(idx, _)| idx).collect();
                assert_eq!(indices.first().copied(), Some(g.first_index()));
                assert_eq!(indices.len(), g.len());
                (g.file_index(), g.first_index()..g.first_index() + g.len())
            })
            .collect()
    }

    fn at(file_index: usize, data_row: usize) -> MatchLocation {
        MatchLocation {
            file_index,
            data_row,
        }
    }

    #[test]
    fn results_are_in_file_order_numbered_and_without_empty_files() {
        let cache: HashMap<usize, FileDiffData> = [
            (5, same_both_sides(&["x"])),
            (2, same_both_sides(&["x x"])),
            (3, same_both_sides(&["none"])),
        ]
        .into();
        let mut state = searched("x", &cache);
        assert_eq!(groups(state.results()), [(2, 0..4), (5, 4..6)]);
        assert_eq!(state.total_matches(), 6);
        assert_eq!(state.select(5), Some(at(5, 0)));
        assert_eq!(state.select(6), None);
    }

    #[test]
    fn results_sort_files_given_out_of_order() {
        let search = |f| {
            let data = SearchableFileData::from_diff_data(&same_both_sides(&["x"]));
            FileMatches::search(f, data, "x")
        };
        let results = SearchResults::new(vec![search(9), search(4), search(1)]);
        assert_eq!(groups(&results), [(1, 0..2), (4, 2..4), (9, 4..6)]);
    }

    #[test]
    fn file_matches_are_in_row_then_side_then_offset_order() {
        let data = make_diff_data(vec!["x", "x x"], vec!["x x", "x"], vec![both(0), both(1)]);
        let order: Vec<_> = matches_in(&data, "x")
            .into_iter()
            .map(|m| (m.data_row, m.side, m.range.start))
            .collect();
        assert_eq!(
            order,
            [
                (0, MatchSide::Left, 0),
                (0, MatchSide::Right, 0),
                (0, MatchSide::Right, 2),
                (1, MatchSide::Left, 0),
                (1, MatchSide::Left, 2),
                (1, MatchSide::Right, 0),
            ]
        );
    }

    #[test]
    fn applying_results_drops_excluded_files() {
        let cache: HashMap<usize, FileDiffData> =
            [(0, same_both_sides(&["x"])), (1, same_both_sides(&["x"]))].into();
        let mut state = searched("x", &cache);
        let files = cache
            .iter()
            .map(|(&f, d)| FileMatches::search(f, SearchableFileData::from_diff_data(d), "x"))
            .collect();
        state.apply_background_results("x", SearchResults::new(files), |f| f == 0);
        assert_eq!(groups(state.results()), [(1, 0..2)]);
        assert_eq!(state.current(), Some(at(1, 0)));
    }

    #[test]
    fn result_lines_read_the_side_they_matched() {
        let data = make_diff_data(
            vec!["keep x", "old x"],
            vec!["keep x", "new x"],
            vec![
                both(0),
                AlignedRow::LeftOnly { left_line: 1 },
                AlignedRow::RightOnly { right_line: 1 },
            ],
        );
        let state = searched("x", &[(0, data)].into());
        let group = state.results().groups().next().expect("one file matched");
        let lines: Vec<_> = group.entries().map(|(_, e)| e.line()).collect();
        let line = |line_num, text, at| {
            Some(ResultLine {
                line_num,
                text,
                range: at..at + 1,
            })
        };
        assert_eq!(
            lines,
            [
                line(1, "keep x", 5),
                line(1, "keep x", 5),
                line(2, "old x", 4),
                line(2, "new x", 4),
            ]
        );
    }

    #[test]
    fn navigation_wraps_across_files() {
        let cache = [
            (0, same_both_sides(&["test line"])),
            (1, same_both_sides(&["no", "another test"])),
        ]
        .into();
        let mut state = searched("test", &cache);
        assert_eq!(state.total_matches(), 4);
        assert_eq!(state.current(), Some(at(0, 0)));

        assert_eq!(state.next_match(), Some(at(0, 0)));
        assert_eq!(state.next_match(), Some(at(1, 1)));
        assert_eq!(state.current_index(), Some(2));
        assert_eq!(state.next_match(), Some(at(1, 1)));
        assert_eq!(state.next_match(), Some(at(0, 0)));
        assert_eq!(state.current_index(), Some(0));
        assert_eq!(state.prev_match(), Some(at(1, 1)));
        assert_eq!(state.current_index(), Some(3));

        assert_eq!(state.select(1), Some(at(0, 0)));
        assert_eq!(state.current_index(), Some(1));
        assert_eq!(state.select(4), None);
        assert_eq!(state.current_index(), Some(1));
    }

    #[test]
    fn navigation_without_matches_does_nothing() {
        let mut state = searched("zzz", &[(0, same_both_sides(&["a"]))].into());
        assert!(!state.has_matches());
        assert_eq!(state.next_match(), None);
        assert_eq!(state.prev_match(), None);
        assert_eq!(state.current(), None);
        assert_eq!(state.current_index(), None);
        assert!(!state.scroll_to_current);
    }

    #[test]
    fn fewer_results_clamp_the_current_match() {
        let mut state = searched("t", &[(0, same_both_sides(&["tt"]))].into());
        state.select(3);
        search_corpus(&mut state, &[(0, same_both_sides(&["t"]))].into());
        assert_eq!(state.current_index(), Some(0));
    }

    #[test]
    fn stale_query_results_are_dropped() {
        let mut state = SearchState {
            query: "new".into(),
            searching: true,
            ..SearchState::default()
        };
        let data = SearchableFileData::from_diff_data(&same_both_sides(&["old"]));
        let results = SearchResults::new(vec![FileMatches::search(0, data, "old")]);
        state.apply_background_results("old", results, |_| false);
        assert!(!state.searching);
        assert!(!state.has_matches());
    }

    #[test]
    fn forget_files_keeps_focus_on_the_same_match() {
        let cache = [
            (0, same_both_sides(&["x"])),
            (1, same_both_sides(&["x"])),
            (2, same_both_sides(&["x", "x"])),
        ]
        .into();
        let mut state = searched("x", &cache);
        state.select(6); // file 2, row 1, left
        state.forget_files(|f| f == 1);
        assert_eq!(state.current_index(), Some(4));
        assert_eq!(state.current(), Some(at(2, 1)));
        assert_eq!(groups(state.results()), [(0, 0..2), (2, 2..6)]);
    }

    #[test]
    fn forget_files_moves_focus_off_a_forgotten_file() {
        let cache = [
            (0, same_both_sides(&["x"])),
            (1, same_both_sides(&["x"])),
            (2, same_both_sides(&["x"])),
        ]
        .into();
        let mut state = searched("x", &cache);
        state.select(3); // file 1, right
        state.forget_files(|f| f == 1);
        assert_eq!(state.current(), Some(at(2, 0)));
        assert_eq!(state.current_index(), Some(2));

        // Forgetting the last file wraps focus to the first match.
        state.forget_files(|f| f == 2);
        assert_eq!(state.current_index(), Some(0));
        assert_eq!(state.current(), Some(at(0, 0)));

        state.forget_files(|_| true);
        assert!(!state.has_matches());
        assert_eq!(state.current(), None);
    }

    #[test]
    fn highlights_cover_a_row_and_mark_the_focused_match() {
        let cache: HashMap<usize, FileDiffData> = [(0, same_both_sides(&["x", "y", "x x"]))].into();
        let mut state = searched("x", &cache);
        state.select(3); // row 2, left, second "x"

        let hl = state.highlights_for(0, &cache[&0]);
        let row = |r| -> Vec<_> {
            hl.row(r)
                .iter()
                .map(|(m, cur)| (m.side, m.range.clone(), cur))
                .collect()
        };
        assert_eq!(
            row(0),
            [
                (MatchSide::Left, 0..1, false),
                (MatchSide::Right, 0..1, false)
            ]
        );
        assert_eq!(row(1), []);
        assert_eq!(
            row(2),
            [
                (MatchSide::Left, 0..1, false),
                (MatchSide::Left, 2..3, true),
                (MatchSide::Right, 0..1, false),
                (MatchSide::Right, 2..3, false),
            ]
        );
        assert_eq!(row(3), []);
        assert_eq!(state.highlights_for(1, &cache[&0]).row(0).iter().count(), 0);
    }

    #[test]
    fn highlights_skip_diff_data_they_were_not_computed_on() {
        let cache: HashMap<usize, FileDiffData> = [(0, same_both_sides(&["x"]))].into();
        let state = searched("x", &cache);
        let replaced = same_both_sides(&["x"]);
        assert_eq!(state.highlights_for(0, &cache[&0]).row(0).iter().count(), 2);
        assert_eq!(state.highlights_for(0, &replaced).row(0).iter().count(), 0);
    }

    #[test]
    fn test_basic_search() {
        let data = make_diff_data(
            vec!["hello world", "foo bar"],
            vec!["hello world", "baz qux"],
            vec![
                both(0),
                AlignedRow::Both {
                    left_line: 1,
                    right_line: 1,
                    modified: true,
                },
            ],
        );

        let matches = matches_in(&data, "hello");
        // "hello" appears in row 0, both left and right (same content).
        assert_eq!(
            matches,
            [
                LineMatch {
                    data_row: 0,
                    side: MatchSide::Left,
                    range: 0..5
                },
                LineMatch {
                    data_row: 0,
                    side: MatchSide::Right,
                    range: 0..5
                },
            ]
        );
    }

    #[test]
    fn test_case_insensitive() {
        let data = make_diff_data(vec!["Hello WORLD"], vec!["hello world"], vec![both(0)]);
        assert_eq!(matches_in(&data, "hello world").len(), 2); // Both sides match.
    }

    #[test]
    fn test_left_only_right_only() {
        let data = make_diff_data(
            vec!["removed line"],
            vec!["added line"],
            vec![
                AlignedRow::LeftOnly { left_line: 0 },
                AlignedRow::RightOnly { right_line: 0 },
            ],
        );

        let matches = matches_in(&data, "line");
        assert_eq!(matches.len(), 2);
        assert_eq!((matches[0].data_row, matches[0].side), (0, MatchSide::Left));
        assert_eq!(
            (matches[1].data_row, matches[1].side),
            (1, MatchSide::Right)
        );
    }

    #[test]
    fn test_empty_query() {
        assert_eq!(matches_in(&same_both_sides(&["hello"]), ""), []);
    }

    #[test]
    fn test_no_matches() {
        let data = make_diff_data(vec!["hello"], vec!["world"], vec![both(0)]);
        assert_eq!(matches_in(&data, "xyz"), []);
    }

    #[test]
    fn test_multiple_matches_same_line() {
        let data = make_diff_data(vec!["abcabc"], vec!["defdef"], vec![both(0)]);
        let ranges: Vec<_> = matches_in(&data, "abc")
            .into_iter()
            .map(|m| m.range)
            .collect();
        assert_eq!(ranges, [0..3, 3..6]);
    }

    #[test]
    fn test_unicode_byte_offsets() {
        // "café " is 6 bytes (c=1, a=1, f=1, é=2, space=1), so "latte" starts at byte 6.
        let matches = matches_in(&same_both_sides(&["café latte"]), "latte");
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].range, 6..11);
    }

    #[test]
    fn test_too_large_file() {
        let mut data = same_both_sides(&["hello"]);
        data.placeholder = Some(crate::domain::file_diff::Placeholder::TooLarge(
            "Too large".into(),
        ));
        assert_eq!(matches_in(&data, "hello"), []);
    }

    #[test]
    fn test_byte_to_char_offset() {
        assert_eq!(byte_offset_to_char_offset("hello", 0), 0);
        assert_eq!(byte_offset_to_char_offset("hello", 5), 5);
        // "café" = c(1) a(1) f(1) é(2) = 5 bytes, 4 chars
        assert_eq!(byte_offset_to_char_offset("café", 5), 4);
        // Byte offset 3 is start of é, which is char index 3.
        assert_eq!(byte_offset_to_char_offset("café", 3), 3);
    }

    #[test]
    fn test_research_covers_newly_loaded_file() {
        let mut cache: HashMap<usize, FileDiffData> = [(0, same_both_sides(&["test"]))].into();
        let mut state = searched("test", &cache);
        assert_eq!(state.total_matches(), 2);

        // Add file 1 (background thread delivered it).
        cache.insert(1, same_both_sides(&["test again"]));
        search_corpus(&mut state, &cache);
        assert_eq!(state.total_matches(), 4);
    }

    /// Run `find_in_line` for a query, optionally suppressing the ASCII fast
    /// path to force the char-based fallback.
    fn line_matches(line: &str, query: &str, allow_ascii: bool) -> Vec<Range<usize>> {
        let lower: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
        let ascii: Option<Vec<u8>> = (allow_ascii && lower.iter().all(char::is_ascii))
            .then(|| lower.iter().map(|&c| c as u8).collect());
        let prepared = PreparedQuery {
            lower: &lower,
            ascii: ascii.as_deref(),
        };
        let mut out = Vec::new();
        let mut scratch = LineScratch::default();
        find_in_line(line, prepared, &mut scratch, |r| out.push(r));
        out
    }

    #[test]
    fn test_ascii_fast_path_matches_char_path() {
        let cases = [
            ("Config CONFIG config", "config"),
            ("aaaa", "aa"), // overlapping matches
            ("Fn fn FN", "fn"),
            ("no match here", "xyz"),
            ("f", "fn"), // line shorter than query
            ("edge", "edge"),
            ("Kelvin \u{212A} sign", "k"), // non-ASCII line → char path both ways
            ("größe Größe", "größe"),      // non-ASCII query → char path both ways
        ];
        for (line, query) in cases {
            assert_eq!(
                line_matches(line, query, true),
                line_matches(line, query, false),
                "fast path diverges for {line:?} / {query:?}"
            );
        }
    }

    #[test]
    fn test_ascii_fast_path_ranges() {
        assert_eq!(
            line_matches("Config x config", "config", true),
            [0..6, 9..15]
        );
    }
}
