use std::collections::HashMap;
use std::ops::Range;
use std::path::Path;
use syntect::highlighting::{
    Color as SyntectColor, FontStyle as SyntectFontStyle, Highlighter as ThemeHighlighter,
    Style as SyntectStyle, Theme, ThemeSet,
};
use syntect::parsing::{
    BasicScopeStackOp, ParseState, Scope, ScopeError, ScopeStack, ScopeStackOp, SyntaxReference,
    SyntaxSet,
};

pub mod cache;

/// A styled span for a single segment of a line.
/// Combines syntax highlighting (foreground) with diff annotation (background).
#[derive(Debug, Clone, PartialEq)]
pub struct StyledSpan {
    /// Byte range into the line string.
    pub range: Range<usize>,
    /// Foreground color (from syntax highlighting).
    pub fg: [u8; 4], // RGBA
    /// Background color (from diff annotation).
    pub bg: [u8; 4], // RGBA
    /// Whether text is bold.
    pub bold: bool,
    /// Whether text is italic.
    pub italic: bool,
}

/// A span style, de-duplicated per file into a small table. A theme yields a
/// few dozen distinct (fg, bg, flags) combinations, shared by thousands of spans.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpanStyle {
    pub fg: [u8; 4],
    pub bg: [u8; 4],
    pub bold: bool,
    pub italic: bool,
}

/// A packed styled span: byte range into the line plus a style-table index.
/// 8 bytes vs 40 for `StyledSpan`; spans longer than `u16::MAX` bytes are
/// split into same-style chunks at build time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PackedSpan {
    pub start: u32,
    pub len: u16,
    pub style: u16,
}

impl PackedSpan {
    pub fn range(self) -> Range<usize> {
        self.start as usize..self.start as usize + self.len as usize
    }
}

/// Interns `SpanStyle`s into a compact table during composition.
#[derive(Default)]
pub struct StyleInterner {
    styles: Vec<SpanStyle>,
    lookup: std::collections::HashMap<SpanStyle, u16>,
}

impl StyleInterner {
    pub fn intern(&mut self, style: SpanStyle) -> u16 {
        if let Some(&id) = self.lookup.get(&style) {
            return id;
        }
        // A full table is practically impossible (styles are theme scopes ×
        // diff backgrounds); degrade to style 0 rather than grow past u16.
        if self.styles.len() > usize::from(u16::MAX) {
            return 0;
        }
        let id = self.styles.len() as u16;
        self.styles.push(style);
        self.lookup.insert(style, id);
        id
    }

    /// Consume the interner, keeping only the table.
    pub fn finish(self) -> Vec<SpanStyle> {
        self.styles
    }
}

/// Flat per-row styled spans: one contiguous span buffer plus a row-offset
/// index. Replaces a `Vec<Vec<StyledSpan>>` — no per-row heap allocation,
/// and styles live in a shared table referenced by index.
#[derive(Default)]
pub struct StyledRows {
    spans: Vec<PackedSpan>,
    /// Row `r`'s spans live at `spans[row_offsets[r]..row_offsets[r + 1]]`.
    row_offsets: Vec<u32>,
}

impl StyledRows {
    pub fn with_row_capacity(rows: usize) -> Self {
        let mut row_offsets = Vec::with_capacity(rows + 1);
        row_offsets.push(0);
        Self {
            spans: Vec::new(),
            row_offsets,
        }
    }

    /// Pack one row of composed spans, interning their styles.
    pub fn push_row(&mut self, row: &[StyledSpan], interner: &mut StyleInterner) {
        for span in row {
            let style = interner.intern(SpanStyle {
                fg: span.fg,
                bg: span.bg,
                bold: span.bold,
                italic: span.italic,
            });
            let mut start = span.range.start;
            while start < span.range.end {
                let len = (span.range.end - start).min(usize::from(u16::MAX));
                self.spans.push(PackedSpan {
                    start: start as u32,
                    len: len as u16,
                    style,
                });
                start += len;
            }
        }
        self.row_offsets.push(self.spans.len() as u32);
    }

    /// Spans for a row; empty for out-of-range rows (e.g. placeholders).
    pub fn row(&self, idx: usize) -> &[PackedSpan] {
        match (self.row_offsets.get(idx), self.row_offsets.get(idx + 1)) {
            (Some(&start), Some(&end)) => &self.spans[start as usize..end as usize],
            _ => &[],
        }
    }

    #[cfg(any(test, feature = "dev-tools"))]
    pub fn span_count(&self) -> usize {
        self.spans.len()
    }

    #[cfg(any(test, feature = "dev-tools"))]
    pub fn row_count(&self) -> usize {
        self.row_offsets.len().saturating_sub(1)
    }
}

/// Cached syntax highlighting data for a file: per-line spans.
pub struct HighlightedFile {
    /// Per-line syntax spans: Vec of (style, byte_range) for each line.
    pub lines: Vec<Vec<SyntaxSpan>>,
}

/// A single syntax-highlighted span within a line.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntaxSpan {
    pub range: Range<usize>,
    pub style: SyntectStyle,
}

/// Lines longer than this are not syntax-highlighted (rendered with the
/// default foreground instead).
const MAX_HIGHLIGHT_LINE_BYTES: usize = 1_000;

type Ops = Vec<(usize, ScopeStackOp)>;

/// Final rows are coloured in batches of this many: alternating parse and
/// colour on every line costs ~2% in cycles.
const COLOUR_BATCH: usize = 64;

/// A row not yet coloured: inside an open branch, or final and waiting for a
/// batch. `line` is the parser's 1-based count, which corrections use.
#[derive(Clone)]
struct Pending<'a> {
    text: &'a str,
    line: Option<usize>,
    ops: Option<Ops>,
}

/// A parse in progress. Only rows a `fail` could still rewrite, plus up to a
/// batch of final ones, are held as ops. The parse state is gone after a parse
/// error, which leaves it unusable.
#[derive(Clone)]
struct Cursor<'a> {
    parse: Option<ParseState>,
    colour: Colour,
    lines_parsed: usize,
    pending: Vec<Pending<'a>>,
}

impl Cursor<'_> {
    fn new(syntax: &SyntaxReference, styler: &Styler) -> Self {
        Self {
            parse: Some(ParseState::new(syntax)),
            colour: Colour {
                path: ScopeStack::new(),
                styles: vec![(0, styler.theme.get_default())],
            },
            lines_parsed: 0,
            pending: Vec::new(),
        }
    }

    /// Colour every pending row into `out`, in order.
    fn flush(&mut self, styler: &mut Styler, out: &mut Vec<Vec<SyntaxSpan>>) {
        for row in self.pending.drain(..) {
            out.push(match row.ops {
                Some(ops) => self.colour.row(styler, row.text, &ops),
                None => Vec::new(),
            });
        }
    }
}

/// Resolves styles for scope stacks, memoised by `(parent stack id, pushed
/// scope)` so a push is usually a lookup. Ids mean nothing outside one memo.
struct Styler<'t> {
    theme: ThemeHighlighter<'t>,
    memo: HashMap<(u32, Scope), (u32, SyntectStyle)>,
}

impl<'t> Styler<'t> {
    fn new(theme: &'t Theme) -> Self {
        Self {
            theme: ThemeHighlighter::new(theme),
            memo: HashMap::new(),
        }
    }
}

/// The scope stack between rows, with each depth's memo id and style. Mirrors
/// syntect's `HighlightState`.
#[derive(Clone)]
struct Colour {
    path: ScopeStack,
    styles: Vec<(u32, SyntectStyle)>,
}

impl Colour {
    /// Same spans as syntect's `HighlightIterator`, which ends the row at the
    /// first op that fails to apply.
    fn row(
        &mut self,
        styler: &mut Styler,
        line: &str,
        ops: &[(usize, ScopeStackOp)],
    ) -> Vec<SyntaxSpan> {
        // Ops index the line with its newline.
        let eol = (line.len() + 1, ScopeStackOp::Noop);
        let mut spans = Vec::new();
        let mut pos = 0;
        for (end, op) in ops.iter().chain([&eol]) {
            let style = self.styles.last().map_or_default(|&(_, style)| style);
            if self.apply(styler, op).is_err() {
                break;
            }
            let range = pos..(*end).min(line.len());
            if !range.is_empty() {
                spans.push(SyntaxSpan { range, style });
            }
            pos = *end;
        }
        spans
    }

    fn apply(&mut self, styler: &mut Styler, op: &ScopeStackOp) -> Result<(), ScopeError> {
        let Self { path, styles } = self;
        path.apply_with_hook(op, |basic, stack| match basic {
            BasicScopeStackOp::Push(scope) => {
                let parent = styles.last().map_or(u32::MAX, |&(id, _)| id);
                let next = styler.memo.len() as u32 + 1;
                let entry = *styler
                    .memo
                    .entry((parent, scope))
                    .or_insert_with(|| (next, styler.theme.style_for_stack(stack)));
                styles.push(entry);
            }
            BasicScopeStackOp::Pop => {
                styles.pop();
            }
        })
    }
}

/// Global highlighting resources (loaded once).
pub struct Highlighter {
    syntax_set: SyntaxSet,
    theme: Theme,
}

impl Highlighter {
    pub fn new(custom_theme_path: Option<&Path>) -> Self {
        let syntax_set = Self::load_syntax_set();
        let theme = match custom_theme_path {
            Some(path) => ThemeSet::get_theme(path).unwrap_or_else(|e| {
                eprintln!("Warning: failed to load theme from {}: {e}", path.display());
                eprintln!("Falling back to default theme.");
                Self::default_theme()
            }),
            None => Self::default_theme(),
        };
        Self { syntax_set, theme }
    }

    /// Load syntax set. Priority: user cache > embedded bundle.
    fn load_syntax_set() -> SyntaxSet {
        // 1. Try user's custom cache (built with `revisa build-cache`).
        if let Some(ss) = cache::load_syntax_cache() {
            return ss;
        }

        // 2. Embedded bundle (always available).
        cache::load_bundled_syntaxes()
    }

    /// Load the default theme embedded from assets/themes/default.tmTheme.
    fn default_theme() -> Theme {
        static BUNDLED_THEME: &[u8] = include_bytes!("../../assets/themes/default.tmTheme");
        let cursor = std::io::Cursor::new(BUNDLED_THEME);
        ThemeSet::load_from_reader(&mut std::io::BufReader::new(cursor))
            .expect("bundled default.tmTheme should be valid")
    }

    /// Get the default foreground color from the theme.
    pub fn default_fg(&self) -> [u8; 4] {
        let fg = self.theme.settings.foreground.unwrap_or(SyntectColor {
            r: 200,
            g: 200,
            b: 200,
            a: 255,
        });
        [fg.r, fg.g, fg.b, fg.a]
    }

    /// Highlight an entire file, returning per-line syntax spans.
    ///
    /// The rendering path goes through [`Self::highlight_pair`]; this is the
    /// unshared-state reference it is checked against.
    #[cfg(any(test, feature = "dev-tools"))]
    pub fn highlight_file(&self, content: &str, filename: &str) -> HighlightedFile {
        let mut styler = Styler::new(&self.theme);
        self.highlight_with(&mut styler, self.detect_syntax(filename, content), content)
    }

    /// Highlight both sides of a diff, parsing their common leading lines once.
    ///
    /// A line's spans depend on the parse state the previous line left behind,
    /// so only a run starting at line 0 can be shared: after at most
    /// `shared_prefix` equal lines the state is cloned and each side continues
    /// independently. Reuse also needs both names to resolve to the same
    /// syntax, which a rename can break.
    pub fn highlight_pair(
        &self,
        old_content: &str,
        new_content: &str,
        old_filename: &str,
        new_filename: &str,
        shared_prefix: usize,
    ) -> (HighlightedFile, HighlightedFile) {
        let old_syntax = self.detect_syntax(old_filename, old_content);
        let new_syntax = self.detect_syntax(new_filename, new_content);

        let mut styler = Styler::new(&self.theme);
        if shared_prefix == 0 || !std::ptr::eq(old_syntax, new_syntax) {
            return (
                self.highlight_with(&mut styler, old_syntax, old_content),
                self.highlight_with(&mut styler, new_syntax, new_content),
            );
        }

        let old_lines: Vec<&str> = old_content.lines().collect();
        let new_lines: Vec<&str> = new_content.lines().collect();
        // The diff's line indexing can disagree with `str::lines` (a lone `\r`),
        // so share only the lines that really are equal.
        let split = old_lines
            .iter()
            .zip(&new_lines)
            .take(shared_prefix)
            .take_while(|(a, b)| a == b)
            .count();
        let mut buf = String::with_capacity(256);
        let mut old_cursor = Cursor::new(old_syntax, &styler);
        let mut old_out = Vec::with_capacity(old_lines.len());
        self.parse_into(
            &mut styler,
            &mut old_cursor,
            &old_lines[..split],
            &mut buf,
            &mut old_out,
        );

        // A branch open at the split can resolve differently on each side and
        // correct the pending prefix rows on one side only.
        let mut new_cursor = old_cursor.clone();
        let mut new_out = old_out.clone();
        self.parse_into(
            &mut styler,
            &mut old_cursor,
            &old_lines[split..],
            &mut buf,
            &mut old_out,
        );
        self.parse_into(
            &mut styler,
            &mut new_cursor,
            &new_lines[split..],
            &mut buf,
            &mut new_out,
        );
        old_cursor.flush(&mut styler, &mut old_out);
        new_cursor.flush(&mut styler, &mut new_out);

        (
            HighlightedFile { lines: old_out },
            HighlightedFile { lines: new_out },
        )
    }

    fn highlight_with(
        &self,
        styler: &mut Styler,
        syntax: &SyntaxReference,
        content: &str,
    ) -> HighlightedFile {
        let lines: Vec<&str> = content.lines().collect();
        let mut cursor = Cursor::new(syntax, styler);
        let mut buf = String::with_capacity(256);
        let mut out = Vec::with_capacity(lines.len());
        self.parse_into(styler, &mut cursor, &lines, &mut buf, &mut out);
        cursor.flush(styler, &mut out);
        HighlightedFile { lines: out }
    }

    /// Parse `lines` as the rows following `out`, appending each row's spans
    /// once no `fail` can rewrite it. Call [`Cursor::flush`] after the last line.
    fn parse_into<'a>(
        &self,
        styler: &mut Styler,
        cursor: &mut Cursor<'a>,
        lines: &[&'a str],
        buf: &mut String,
        out: &mut Vec<Vec<SyntaxSpan>>,
    ) {
        for &text in lines {
            let Some(state) = cursor.parse.as_mut() else {
                out.push(Vec::new());
                continue;
            };
            let mut row = Pending {
                text,
                line: None,
                ops: None,
            };
            // Very long lines (minified content) render with the default
            // style: regex cost grows with line length — pathologically so
            // under fancy-regex — and highlighting adds nothing there.
            // The parse state carries over the skipped line unchanged.
            if text.len() <= MAX_HIGHLIGHT_LINE_BYTES {
                // syntect expects the line with its newline for state tracking.
                buf.clear();
                buf.push_str(text);
                buf.push('\n');
                cursor.lines_parsed += 1;
                if let Ok(parsed) = state.parse_line(buf, &self.syntax_set) {
                    // Later entries may re-cover earlier ones; the last one wins.
                    for (line, ops) in parsed.replayed {
                        match cursor
                            .pending
                            .iter_mut()
                            .rev()
                            .find(|p| p.line == Some(line))
                        {
                            Some(p) => p.ops = Some(ops),
                            None => debug_assert!(false, "correction for unknown line {line}"),
                        }
                    }
                    row.line = Some(cursor.lines_parsed);
                    row.ops = Some(parsed.ops);
                } else {
                    cursor.parse = None;
                }
            }
            cursor.pending.push(row);
            let flush_now = match &cursor.parse {
                None => true,
                Some(state) => !state.is_speculative() && cursor.pending.len() >= COLOUR_BATCH,
            };
            if flush_now {
                cursor.flush(styler, out);
            }
        }
    }

    /// Pick a syntax for `filename`, falling back to `content`'s first line
    /// when the name is unrecognized.
    ///
    /// Deliberately avoids `SyntaxSet::find_syntax_for_file`, which opens
    /// `filename` from disk: the name here is relative to the diff root, so
    /// that resolves against the process CWD and matches an unrelated file.
    fn detect_syntax(&self, filename: &str, content: &str) -> &SyntaxReference {
        let path = Path::new(filename);
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let extension = path.extension().and_then(|x| x.to_str()).unwrap_or("");
        self.syntax_set
            .find_syntax_by_extension(name)
            .or_else(|| self.syntax_set.find_syntax_by_extension(extension))
            .or_else(|| {
                content
                    .lines()
                    .next()
                    .filter(|l| l.len() <= MAX_HIGHLIGHT_LINE_BYTES)
                    .and_then(|l| self.syntax_set.find_syntax_by_first_line(l))
            })
            .unwrap_or_else(|| self.syntax_set.find_syntax_plain_text())
    }
}

/// Diff background kind for compositing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffBg {
    /// Unchanged line — use theme default background.
    None,
    /// Added line (right side).
    Added,
    /// Removed line (left side).
    Removed,
    /// Modified line (old side).
    ModifiedOld,
    /// Modified line (new side).
    ModifiedNew,
}

/// Configurable colors for diff backgrounds.
#[derive(Debug, Clone, Copy)]
pub struct DiffBgColors {
    pub added: [u8; 4],
    pub removed: [u8; 4],
}

impl DiffBgColors {
    pub fn resolve(self, bg: DiffBg) -> [u8; 4] {
        match bg {
            DiffBg::None => [0, 0, 0, 0],
            DiffBg::Added | DiffBg::ModifiedNew => self.added,
            DiffBg::Removed | DiffBg::ModifiedOld => self.removed,
        }
    }
}

/// Compose syntax highlighting spans with a diff background into final styled spans.
pub fn compose_line(
    syntax_spans: &[SyntaxSpan],
    diff_bg: DiffBg,
    line_len: usize,
    default_fg: [u8; 4],
    colors: DiffBgColors,
) -> Vec<StyledSpan> {
    let bg = colors.resolve(diff_bg);

    if syntax_spans.is_empty() {
        // No syntax highlighting — single span for the whole line.
        if line_len == 0 {
            return vec![];
        }
        return vec![StyledSpan {
            range: 0..line_len,
            fg: default_fg,
            bg,
            bold: false,
            italic: false,
        }];
    }

    syntax_spans
        .iter()
        .map(|syn| StyledSpan {
            range: syn.range.clone(),
            fg: [
                syn.style.foreground.r,
                syn.style.foreground.g,
                syn.style.foreground.b,
                syn.style.foreground.a,
            ],
            bg,
            bold: syn.style.font_style.contains(SyntectFontStyle::BOLD),
            italic: syn.style.font_style.contains(SyntectFontStyle::ITALIC),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use syntect::highlighting::{Color, FontStyle, Style};

    fn make_syntax_span(range: Range<usize>, r: u8, g: u8, b: u8) -> SyntaxSpan {
        SyntaxSpan {
            range,
            style: Style {
                foreground: Color { r, g, b, a: 255 },
                background: Color {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 0,
                },
                font_style: FontStyle::empty(),
            },
        }
    }

    fn test_colors() -> DiffBgColors {
        DiffBgColors {
            added: [0x1C, 0x4D, 0x2A, 255],
            removed: [0x3A, 0x1E, 0x1E, 255],
        }
    }

    #[test]
    fn test_compose_empty_line() {
        let result = compose_line(&[], DiffBg::None, 0, [200, 200, 200, 255], test_colors());
        assert_eq!(result, []);
    }

    #[test]
    fn test_compose_no_syntax_spans() {
        let result = compose_line(&[], DiffBg::Added, 10, [200, 200, 200, 255], test_colors());
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].range, 0..10);
        assert_eq!(result[0].bg, [0x1C, 0x4D, 0x2A, 255]);
        assert_eq!(result[0].fg, [200, 200, 200, 255]);
    }

    #[test]
    fn test_compose_with_syntax_spans() {
        let spans = vec![
            make_syntax_span(0..5, 255, 0, 0),  // red keyword
            make_syntax_span(5..10, 0, 255, 0), // green string
        ];
        let result = compose_line(
            &spans,
            DiffBg::ModifiedNew,
            10,
            [200, 200, 200, 255],
            test_colors(),
        );
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].fg, [255, 0, 0, 255]);
        assert_eq!(result[0].bg, [0x1C, 0x4D, 0x2A, 255]); // modified new bg (same as added)
        assert_eq!(result[1].fg, [0, 255, 0, 255]);
        assert_eq!(result[1].bg, [0x1C, 0x4D, 0x2A, 255]);
    }

    #[test]
    fn test_compose_preserves_bold_italic() {
        let spans = vec![SyntaxSpan {
            range: 0..5,
            style: Style {
                foreground: Color {
                    r: 100,
                    g: 100,
                    b: 100,
                    a: 255,
                },
                background: Color {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 0,
                },
                font_style: FontStyle::BOLD | FontStyle::ITALIC,
            },
        }];
        let result = compose_line(&spans, DiffBg::None, 5, [200, 200, 200, 255], test_colors());
        assert!(result[0].bold);
        assert!(result[0].italic);
    }

    #[test]
    fn test_compose_unchanged_has_transparent_bg() {
        let spans = vec![make_syntax_span(0..5, 100, 100, 100)];
        let result = compose_line(&spans, DiffBg::None, 5, [200, 200, 200, 255], test_colors());
        assert_eq!(result[0].bg, [0, 0, 0, 0]); // transparent
    }

    /// Sharing the parse of the common prefix must not change what either
    /// side produces. The fork point comes from the line diff, so anything
    /// that makes `str::lines` and the diff's line indexing disagree — CRLF,
    /// a missing final newline, a bare trailing `\r` — lands the fork on the
    /// wrong line and corrupts every line after it.
    #[test]
    fn test_highlight_pair_matches_independent_highlighting() {
        use crate::domain::diff::{diff_lines, leading_equal_lines};

        let long = "x".repeat(MAX_HIGHLIGHT_LINE_BYTES + 10);
        let cases: &[(&str, &str, &str, &str)] = &[
            // Shared prefix, then a divergence.
            (
                "fn a() {}\nfn b() {}\nfn c() {}\n",
                "fn a() {}\nfn b() {}\nfn d() {}\n",
                "x.rs",
                "x.rs",
            ),
            // Pure append: the whole old side is prefix.
            ("fn a() {}\n", "fn a() {}\nfn b() {}\n", "x.rs", "x.rs"),
            // Edit on line 0: no prefix at all.
            (
                "fn a() {}\nfn b() {}\n",
                "fn z() {}\nfn b() {}\n",
                "x.rs",
                "x.rs",
            ),
            // CRLF on both sides, and mixed with LF.
            ("a\r\nb\r\nc\r\n", "a\r\nb\r\nd\r\n", "x.rs", "x.rs"),
            (
                "let a = 1;\nlet b = 2;\r\n",
                "let a = 1;\nlet c = 2;\r\n",
                "x.rs",
                "x.rs",
            ),
            // Line endings differ across sides: the prefix must not be shared
            // on lines that only look equal after `\r` stripping.
            ("a\r\nb\r\n", "a\nb\n", "x.rs", "x.rs"),
            // No trailing newline, and a bare `\r` ending the content.
            ("a\nb\nc", "a\nb\nd", "x.rs", "x.rs"),
            ("a\nb\r", "a\nc\r", "x.rs", "x.rs"),
            // Empty sides (added / deleted files).
            ("", "fn a() {}\n", "x.rs", "x.rs"),
            ("fn a() {}\n", "", "x.rs", "x.rs"),
            ("", "", "x.rs", "x.rs"),
            // Blank lines inside the prefix.
            ("a\n\n\nb\n", "a\n\n\nc\n", "x.rs", "x.rs"),
            // A line too long to highlight, inside the shared prefix.
            (
                &format!("fn a() {{}}\n{long}\nfn b() {{}}\n"),
                &format!("fn a() {{}}\n{long}\nfn c() {{}}\n"),
                "x.rs",
                "x.rs",
            ),
            // A lone `\r` is a line break to the diff but not to `str::lines`,
            // so the diff's prefix count names different lines here.
            ("a\rb\nfoo(bar);\n", "a\rb\nx\n", "x.rs", "x.rs"),
            // A prefix longer than a colour batch: the split clones flushed
            // rows and a pending window.
            (
                &format!("{}fn a() {{}}\n", "let x = 1;\n".repeat(100)),
                &format!("{}fn b() {{}}\n", "let x = 1;\n".repeat(100)),
                "x.rs",
                "x.rs",
            ),
            // The same, with the long prefix ending inside an open branch.
            (
                &format!(
                    "{}const f = (\n  a,\n): Foo => 1;\n",
                    "let x = 1;\n".repeat(100)
                ),
                &format!("{}const f = (\n  a,\n);\n", "let x = 1;\n".repeat(100)),
                "x.ts",
                "x.ts",
            ),
            // Rename across languages: same prefix text, different syntax.
            ("a = 1\nb = 2\n", "a = 1\nb = 3\n", "x.rs", "x.py"),
        ];

        let h = Highlighter::new(None);
        for (old, new, old_name, new_name) in cases {
            let prefix = leading_equal_lines(&diff_lines(old, new).ops);
            let (got_old, got_new) = h.highlight_pair(old, new, old_name, new_name, prefix);
            let want_old = h.highlight_file(old, old_name);
            let want_new = h.highlight_file(new, new_name);
            assert_eq!(
                got_old.lines, want_old.lines,
                "old side differs for {old:?} -> {new:?} (prefix {prefix})"
            );
            assert_eq!(
                got_new.lines, want_new.lines,
                "new side differs for {old:?} -> {new:?} (prefix {prefix})"
            );
        }
    }

    /// The style of the span covering byte `at` of `row`.
    fn style_at(file: &HighlightedFile, row: usize, at: usize) -> Option<SyntectStyle> {
        file.lines[row]
            .iter()
            .find(|s| s.range.contains(&at))
            .map(|s| s.style)
    }

    /// A cross-line `fail` rewrites rows already parsed; the arrow's return
    /// type must end up styled like an unambiguous annotation.
    #[test]
    fn test_highlight_applies_cross_line_corrections() {
        let h = Highlighter::new(None);
        let content = "const f = (\n  a: number,\n): Foo => ({\n  x: 1,\n});\nlet y: Foo = 1;\n";
        let got = h.highlight_file(content, "x.ts");
        let annotation = style_at(&got, 5, "let y: ".len());
        assert!(annotation.is_some());
        assert_eq!(style_at(&got, 2, "): ".len()), annotation);
        let covered: usize = got.lines[2].iter().map(|s| s.range.len()).sum();
        assert_eq!(covered, "): Foo => ({".len());
    }

    /// A branch held open for more than a colour batch must keep its rows
    /// uncoloured until it resolves.
    #[test]
    fn test_highlight_branch_spanning_a_batch() {
        let h = Highlighter::new(None);
        let params = "  a,\n".repeat(COLOUR_BATCH + 10);
        let content = format!("const f = (\n{params}): Foo => 1;\nlet y: Foo = 1;\n");
        let got = h.highlight_file(&content, "x.ts");
        let close = COLOUR_BATCH + 11;
        let annotation = style_at(&got, close + 1, "let y: ".len());
        assert!(annotation.is_some());
        assert_eq!(style_at(&got, close, "): ".len()), annotation);
    }

    /// A skipped long row inside the speculative window must not shift where
    /// corrections land.
    #[test]
    fn test_highlight_corrections_skip_long_rows() {
        let h = Highlighter::new(None);
        let long = format!("  // {}", "x".repeat(MAX_HIGHLIGHT_LINE_BYTES));
        let content = format!(
            "const f = (\n  a,\n{long}\n  b\n): Foo => ({{\n  x: 1,\n}});\nlet y: Foo = 1;\n"
        );
        let got = h.highlight_file(&content, "x.ts");
        assert_eq!(got.lines[2], []);
        let annotation = style_at(&got, 7, "let y: ".len());
        assert!(annotation.is_some());
        assert_eq!(style_at(&got, 4, "): ".len()), annotation);
        assert_eq!(style_at(&got, 1, 2), style_at(&got, 3, 2));
    }

    /// A branch open at the shared-prefix split resolves differently per side,
    /// so each side corrects its own copy of the prefix rows.
    #[test]
    fn test_highlight_pair_corrects_prefix_per_side() {
        use crate::domain::diff::{diff_lines, leading_equal_lines};

        let h = Highlighter::new(None);
        let old = "const f = (\n  a,\n  b\n): Foo => ({\n  x: 1,\n});\n";
        let new = "const f = (\n  a,\n  b\n);\n";
        let prefix = leading_equal_lines(&diff_lines(old, new).ops);
        assert_eq!(prefix, 3);
        let (got_old, got_new) = h.highlight_pair(old, new, "x.ts", "x.ts", prefix);
        assert_eq!(got_old.lines, h.highlight_file(old, "x.ts").lines);
        assert_eq!(got_new.lines, h.highlight_file(new, "x.ts").lines);
        assert_ne!(got_old.lines[1], got_new.lines[1]);
    }

    /// End of file while a branch is still open keeps the uncorrected rows.
    /// These are also the prefix rows of the per-side test, so its split
    /// happens with all three rows pending.
    #[test]
    fn test_highlight_eof_while_speculative() {
        let h = Highlighter::new(None);
        let mut styler = Styler::new(&h.theme);
        let lines = ["const f = (", "  a,", "  b"];
        let mut cursor = Cursor::new(h.detect_syntax("x.ts", ""), &styler);
        let (mut buf, mut out) = (String::new(), Vec::new());
        h.parse_into(&mut styler, &mut cursor, &lines, &mut buf, &mut out);
        assert!(
            cursor
                .parse
                .as_ref()
                .is_some_and(ParseState::is_speculative)
        );
        assert_eq!((out.len(), cursor.pending.len()), (0, 3));
        cursor.flush(&mut styler, &mut out);
        assert_eq!(out.len(), 3);
        assert!(out.iter().all(|row| !row.is_empty()));
    }

    /// The memoised colour pass gives the same spans as syntect's own.
    #[test]
    fn test_highlight_matches_syntect_colouring() {
        use syntect::highlighting::{HighlightIterator, HighlightState};

        let h = Highlighter::new(None);
        let theme = ThemeHighlighter::new(&h.theme);
        for (name, content) in [
            ("app.rs", include_str!("../app.rs")),
            (
                "x.md",
                "# Title\n\nSome *emphasis* and `code`.\n\n- item\n  1. nested\n\n```rust\nfn main() {}\n```\n",
            ),
            ("ci.yaml", include_str!("../../.github/workflows/ci.yaml")),
        ] {
            let mut parse = ParseState::new(h.detect_syntax(name, content));
            let mut state = HighlightState::new(&theme, ScopeStack::new());
            let expected: Vec<Vec<SyntaxSpan>> = content
                .lines()
                .map(|line| {
                    let text = format!("{line}\n");
                    let parsed = parse.parse_line(&text, &h.syntax_set).expect("parse");
                    assert!(parsed.replayed.is_empty(), "{name}: needs corrections");
                    let mut pos = 0;
                    HighlightIterator::new(&mut state, &parsed.ops, &text, &theme)
                        .filter_map(|(style, piece)| {
                            let range = pos..(pos + piece.len()).min(line.len());
                            pos += piece.len();
                            (!range.is_empty()).then_some(SyntaxSpan { range, style })
                        })
                        .collect()
                })
                .collect();
            assert_eq!(h.highlight_file(content, name).lines, expected, "{name}");
        }
    }

    /// Stack edge cases real grammars rarely reach: clear/restore, popping
    /// past the bottom, and a restore with nothing cleared (an apply error).
    #[test]
    fn test_colour_row_matches_syntect_on_stack_edge_cases() {
        use syntect::highlighting::{HighlightIterator, HighlightState};
        use syntect::parsing::ClearAmount;

        let h = Highlighter::new(None);
        let theme = ThemeHighlighter::new(&h.theme);
        let scope = |s| ScopeStackOp::Push(Scope::new(s).expect("scope"));
        let line = "let x = \"s\";";
        let rows = [
            vec![
                (0, scope("source.rust")),
                (4, scope("variable.other.rust")),
                (5, ScopeStackOp::Clear(ClearAmount::TopN(1))),
                (8, scope("string.quoted.double.rust")),
                (11, ScopeStackOp::Restore),
            ],
            vec![(2, ScopeStackOp::Pop(99)), (6, scope("comment.line.rust"))],
            vec![
                (3, ScopeStackOp::Pop(1)),
                (5, ScopeStackOp::Restore),
                (9, scope("keyword")),
            ],
        ];

        let mut styler = Styler::new(&h.theme);
        let mut colour = Cursor::new(h.detect_syntax("x.rs", ""), &styler).colour;
        let mut state = HighlightState::new(&theme, ScopeStack::new());
        let text = format!("{line}\n");
        for ops in &rows {
            let mut pos = 0;
            let expected: Vec<SyntaxSpan> = HighlightIterator::new(&mut state, ops, &text, &theme)
                .filter_map(|(style, piece)| {
                    let range = pos..(pos + piece.len()).min(line.len());
                    pos += piece.len();
                    (!range.is_empty()).then_some(SyntaxSpan { range, style })
                })
                .collect();
            assert_eq!(colour.row(&mut styler, line, ops), expected, "{ops:?}");
        }
    }

    /// Outside a branch, rows are coloured once a batch is final; no more
    /// than a batch is ever held.
    #[test]
    fn test_highlight_holds_at_most_a_batch_outside_branches() {
        let h = Highlighter::new(None);
        let mut styler = Styler::new(&h.theme);
        let content = "fn a() {}\n".repeat(3 * COLOUR_BATCH + 1);
        let lines: Vec<&str> = content.lines().collect();
        let mut cursor = Cursor::new(h.detect_syntax("x.rs", ""), &styler);
        let (mut buf, mut out) = (String::new(), Vec::new());
        h.parse_into(&mut styler, &mut cursor, &lines, &mut buf, &mut out);
        assert!(cursor.pending.len() < COLOUR_BATCH);
        assert_eq!(out.len() + cursor.pending.len(), lines.len());
        cursor.flush(&mut styler, &mut out);
        assert_eq!(out, h.highlight_file(&content, "x.rs").lines);
    }

    /// A parse error ends the cursor: that row and every later one render
    /// plain, since corrections after an error would be misnumbered.
    #[test]
    fn test_highlight_stops_after_parse_error() {
        use syntect::parsing::{SyntaxDefinition, SyntaxSetBuilder};

        let def = SyntaxDefinition::load_from_str(
            "name: Pop\nscope: source.pop\nfile_extensions: [pop]\ncontexts:\n  main:\n    - match: x\n      push: scope:source.missing\n",
            true,
            None,
        )
        .expect("the syntax loads");
        let mut builder = SyntaxSetBuilder::new();
        builder.add(def);
        let h = Highlighter {
            syntax_set: builder.build(),
            theme: Highlighter::default_theme(),
        };
        let got = h.highlight_file("a\nx\nb\nc\n", "f.pop");
        assert_ne!(got.lines[0], []);
        assert_eq!(got.lines[2..], [[], []]);
    }

    /// Syntax detection reads only its two arguments — never the filesystem.
    ///
    /// Every case below uses a path that does not exist relative to the test
    /// CWD, so any implementation that opens `filename` (as
    /// `SyntaxSet::find_syntax_for_file` does) fails these.
    #[test]
    fn test_detect_syntax_never_touches_disk() {
        let h = Highlighter::new(None);
        let name_of = |file: &str, content: &str| h.detect_syntax(file, content).name.clone();

        // Extensionless script: detected from the shebang in `content`.
        assert_eq!(name_of("scripts/deploy", "#!/bin/bash\necho hi\n"), "Bash");
        assert_eq!(
            name_of("bin/run", "#!/usr/bin/env python3\nprint(1)\n"),
            "Python"
        );
        // A known extension still wins over a contradicting first line.
        assert_eq!(name_of("src/lib.rs", "#!/bin/bash\nfn main() {}\n"), "Rust");
        // Whole-filename match (the syntax lists "Makefile" as an extension).
        assert_eq!(name_of("build/Makefile", "all:\n\techo hi\n"), "Makefile");
        // Nothing to go on — plain text, not a guess.
        assert_eq!(name_of("notes/scratch", "just some prose\n"), "Plain Text");
    }

    /// Detection follows the content, not a same-named file that happens to
    /// exist near the process CWD. `git-revisa` is an extensionless bash
    /// script in the crate root; tests run with CWD there.
    #[test]
    fn test_detect_syntax_ignores_cwd_namesake() {
        assert!(
            std::path::Path::new("git-revisa").exists(),
            "this test needs an extensionless script in the crate root to act \
             as the decoy; if git-revisa was renamed, point it at the new one",
        );
        let h = Highlighter::new(None);
        // Rust content under the decoy's name must not come back as Bash.
        assert_eq!(
            h.detect_syntax("git-revisa", "fn main() {}\n").name,
            "Plain Text"
        );
    }

    #[test]
    fn test_highlighter_creates_successfully() {
        let h = Highlighter::new(None);
        assert_ne!(h.default_fg(), [0, 0, 0, 0]);
    }

    #[test]
    fn test_highlight_file_produces_lines() {
        let h = Highlighter::new(None);
        let content = "fn main() {\n    println!(\"hello\");\n}\n";
        let result = h.highlight_file(content, "test.rs");
        assert_eq!(result.lines.len(), 3);
        // Each line should have at least one span.
        assert_ne!(result.lines[0], []);
    }

    #[test]
    fn test_highlight_file_skips_very_long_lines() {
        let h = Highlighter::new(None);
        let long = "let x = 1; ".repeat(200); // > MAX_HIGHLIGHT_LINE_BYTES
        let content = format!("fn main() {{}}\n{long}\nfn other() {{}}\n");
        let result = h.highlight_file(&content, "test.rs");
        assert_eq!(result.lines.len(), 3);
        assert_ne!(result.lines[0], []);
        // Long line renders plain (empty spans → default fg in compose_line).
        assert_eq!(result.lines[1], []);
        // Following lines are still highlighted.
        assert_ne!(result.lines[2], []);
    }

    #[test]
    fn test_compose_removed_bg() {
        let spans = vec![make_syntax_span(0..3, 100, 100, 100)];
        let result = compose_line(
            &spans,
            DiffBg::Removed,
            3,
            [200, 200, 200, 255],
            test_colors(),
        );
        assert_eq!(result[0].bg, [0x3A, 0x1E, 0x1E, 255]);
    }

    #[test]
    fn test_compose_modified_old_uses_removed_bg() {
        let spans = vec![make_syntax_span(0..3, 100, 100, 100)];
        let result = compose_line(
            &spans,
            DiffBg::ModifiedOld,
            3,
            [200, 200, 200, 255],
            test_colors(),
        );
        assert_eq!(result[0].bg, [0x3A, 0x1E, 0x1E, 255]); // same as removed
    }

    #[test]
    fn test_compose_multiple_spans_preserve_ranges() {
        let spans = vec![
            make_syntax_span(0..3, 255, 0, 0),
            make_syntax_span(3..7, 0, 255, 0),
            make_syntax_span(7..10, 0, 0, 255),
        ];
        let result = compose_line(
            &spans,
            DiffBg::Added,
            10,
            [200, 200, 200, 255],
            test_colors(),
        );
        assert_eq!(result.len(), 3);
        assert_eq!(result[0].range, 0..3);
        assert_eq!(result[1].range, 3..7);
        assert_eq!(result[2].range, 7..10);
    }

    #[test]
    fn test_compose_no_syntax_no_diff_uses_defaults() {
        let result = compose_line(&[], DiffBg::None, 5, [200, 200, 200, 255], test_colors());
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].fg, [200, 200, 200, 255]);
        assert_eq!(result[0].bg, [0, 0, 0, 0]);
        assert!(!result[0].bold);
        assert!(!result[0].italic);
    }

    #[test]
    fn test_diff_bg_colors_resolve_all_variants() {
        let c = test_colors();
        assert_eq!(c.resolve(DiffBg::None), [0, 0, 0, 0]);
        assert_eq!(c.resolve(DiffBg::Added), c.added);
        assert_eq!(c.resolve(DiffBg::Removed), c.removed);
        assert_eq!(c.resolve(DiffBg::ModifiedNew), c.added);
        assert_eq!(c.resolve(DiffBg::ModifiedOld), c.removed);
    }

    fn styled(range: Range<usize>, fg: [u8; 4], bold: bool) -> StyledSpan {
        StyledSpan {
            range,
            fg,
            bg: [0, 0, 0, 0],
            bold,
            italic: false,
        }
    }

    #[test]
    fn test_styled_rows_pack_and_lookup() {
        let mut interner = StyleInterner::default();
        let mut rows = StyledRows::with_row_capacity(3);
        let red = [255, 0, 0, 255];
        let blue = [0, 0, 255, 255];
        rows.push_row(
            &[styled(0..4, red, false), styled(4..9, blue, true)],
            &mut interner,
        );
        rows.push_row(&[], &mut interner);
        rows.push_row(&[styled(2..6, red, false)], &mut interner);
        let styles = interner.finish();

        // red/plain is shared between rows 0 and 2 — three spans, two styles.
        assert_eq!(styles.len(), 2);
        assert_eq!(rows.span_count(), 3);
        assert_eq!(rows.row_count(), 3);

        let r0 = rows.row(0);
        assert_eq!(r0.len(), 2);
        assert_eq!(r0[0].range(), 0..4);
        assert_eq!(styles[usize::from(r0[0].style)].fg, red);
        assert_eq!(r0[1].range(), 4..9);
        assert!(styles[usize::from(r0[1].style)].bold);

        assert_eq!(rows.row(1), []);
        assert_eq!(rows.row(2)[0].style, r0[0].style);
        // Out of range (incl. default-constructed placeholders) → empty.
        assert_eq!(rows.row(3), []);
        assert_eq!(StyledRows::default().row(0), []);
    }

    #[test]
    fn test_styled_rows_splits_oversized_spans() {
        let mut interner = StyleInterner::default();
        let mut rows = StyledRows::with_row_capacity(1);
        let huge = usize::from(u16::MAX) * 2 + 10;
        rows.push_row(&[styled(0..huge, [1, 2, 3, 4], false)], &mut interner);

        let spans = rows.row(0);
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].range(), 0..usize::from(u16::MAX));
        assert_eq!(spans[2].range().end, huge);
        // Chunks are contiguous and same-style.
        assert_eq!(spans[1].range().start, spans[0].range().end);
        assert!(spans.iter().all(|s| s.style == spans[0].style));
    }
}
