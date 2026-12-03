use similar::{ChangeTag, TextDiff};
use std::ops::Range;

/// Result of diffing two files at the line level.
#[derive(Debug, Default)]
pub struct LineDiff {
    /// The operations describing how the old text maps to the new text.
    pub ops: Vec<DiffOp>,
}

/// A single diff operation on a range of lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffOp {
    /// Lines `old_range` and `new_range` are equal.
    Equal {
        old_range: Range<usize>,
        new_range: Range<usize>,
    },
    /// Lines `old_range` were deleted (no corresponding new lines).
    Delete { old_range: Range<usize> },
    /// Lines `new_range` were inserted (no corresponding old lines).
    Insert { new_range: Range<usize> },
    /// Lines `old_range` were replaced by `new_range`.
    Replace {
        old_range: Range<usize>,
        new_range: Range<usize>,
    },
}

/// Compute a line-level diff between two texts.
pub fn diff_lines(old: &str, new: &str) -> LineDiff {
    let text_diff = TextDiff::configure()
        .algorithm(similar::Algorithm::Histogram)
        .diff_lines(old, new);
    let ops = text_diff
        .ops()
        .iter()
        .map(|op| match op {
            similar::DiffOp::Equal {
                old_index,
                new_index,
                len,
            } => DiffOp::Equal {
                old_range: *old_index..*old_index + len,
                new_range: *new_index..*new_index + len,
            },
            similar::DiffOp::Delete {
                old_index, old_len, ..
            } => DiffOp::Delete {
                old_range: *old_index..*old_index + old_len,
            },
            similar::DiffOp::Insert {
                new_index, new_len, ..
            } => DiffOp::Insert {
                new_range: *new_index..*new_index + new_len,
            },
            similar::DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => DiffOp::Replace {
                old_range: *old_index..*old_index + old_len,
                new_range: *new_index..*new_index + new_len,
            },
        })
        .collect();

    LineDiff { ops }
}

/// A stretch of lines one op covers on each side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub old: Range<usize>,
    pub new: Range<usize>,
    /// Whether the op pairs the two ranges up line for line as equal.
    pub equal: bool,
}

/// How the lines of two sides line up: runs that account for every line of
/// both, in order.
pub struct Alignment(Vec<Run>);

impl Alignment {
    /// `None` unless the ranges of `ops` tile `0..old_lines` and
    /// `0..new_lines` in order and its equal runs are as long on both sides.
    pub fn new(ops: &[DiffOp], old_lines: usize, new_lines: usize) -> Option<Self> {
        let (mut old_at, mut new_at) = (0, 0);
        let mut runs = Vec::with_capacity(ops.len());
        for op in ops {
            let (old, new) = match op {
                DiffOp::Equal {
                    old_range,
                    new_range,
                }
                | DiffOp::Replace {
                    old_range,
                    new_range,
                } => (old_range.clone(), new_range.clone()),
                DiffOp::Delete { old_range } => (old_range.clone(), new_at..new_at),
                DiffOp::Insert { new_range } => (old_at..old_at, new_range.clone()),
            };
            let equal = matches!(op, DiffOp::Equal { .. });
            if old.start != old_at
                || new.start != new_at
                || old.end < old_at
                || new.end < new_at
                || (equal && old.len() != new.len())
            {
                return None;
            }
            (old_at, new_at) = (old.end, new.end);
            runs.push(Run { old, new, equal });
        }
        (old_at == old_lines && new_at == new_lines).then_some(Self(runs))
    }

    pub fn runs(&self) -> &[Run] {
        &self.0
    }
}

/// Summary statistics for a file diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffStat {
    /// Number of lines added.
    pub added: usize,
    /// Number of lines deleted.
    pub deleted: usize,
}

/// Compute line-level diff statistics from diff operations.
pub fn diff_stat(ops: &[DiffOp]) -> DiffStat {
    let mut added = 0usize;
    let mut deleted = 0usize;
    for op in ops {
        match op {
            DiffOp::Equal { .. } => {}
            DiffOp::Delete { old_range } => deleted += old_range.len(),
            DiffOp::Insert { new_range } => added += new_range.len(),
            DiffOp::Replace {
                old_range,
                new_range,
            } => {
                deleted += old_range.len();
                added += new_range.len();
            }
        }
    }
    DiffStat { added, deleted }
}

/// Minimum ratio of matching tokens to total tokens for inline refinement.
/// Below this threshold, the lines are too different for word-level highlighting
/// to be useful, so we skip it and treat the entire line as changed.
const INLINE_MIN_RATIO: f32 = 0.4;

/// Lines longer than this get no inline diff (whole line treated as changed).
const INLINE_MAX_LINE_BYTES: usize = 1_000;

/// Compute a word-level diff between an old line and a new line.
/// Returns the byte ranges deleted from the old line and inserted into the new one.
///
/// If the lines are too dissimilar (below `INLINE_MIN_RATIO`), returns no
/// ranges so the caller can fall back to whole-line highlighting.
pub fn diff_inline(old_line: &str, new_line: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    // Skip very long lines (minified content): tokenize + diff cost grows
    // with line length, and word-level highlights aren't readable there.
    if old_line.len() > INLINE_MAX_LINE_BYTES || new_line.len() > INLINE_MAX_LINE_BYTES {
        return (Vec::new(), Vec::new());
    }
    let old_tokens = tokenize(old_line);
    let new_tokens = tokenize(new_line);

    let diff = TextDiff::configure()
        .algorithm(similar::Algorithm::Histogram)
        .diff_slices(&old_tokens, &new_tokens);

    // Check similarity ratio — if too low, inline highlights would be noisy.
    if diff.ratio() < INLINE_MIN_RATIO {
        return (Vec::new(), Vec::new());
    }

    let mut deleted = Vec::new();
    let mut inserted = Vec::new();
    let mut old_offset = 0usize;
    let mut new_offset = 0usize;

    for change in diff.iter_all_changes() {
        let len = change.value().len();
        match change.tag() {
            ChangeTag::Equal => {
                old_offset += len;
                new_offset += len;
            }
            ChangeTag::Delete => {
                deleted.push(old_offset..old_offset + len);
                old_offset += len;
            }
            ChangeTag::Insert => {
                inserted.push(new_offset..new_offset + len);
                new_offset += len;
            }
        }
    }

    (deleted, inserted)
}

/// Tokenize a line into words, whitespace runs, and individual punctuation.
/// This gives better inline diff results than `similar::from_words` which
/// groups consecutive non-whitespace as a single token.
fn tokenize(s: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut chars = s.char_indices().peekable();
    while let Some(&(start, ch)) = chars.peek() {
        if ch.is_alphanumeric() || ch == '_' {
            let mut end = start;
            while let Some(&(i, c)) = chars.peek() {
                if c.is_alphanumeric() || c == '_' {
                    end = i + c.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            tokens.push(&s[start..end]);
        } else if ch.is_whitespace() {
            let mut end = start;
            while let Some(&(i, c)) = chars.peek() {
                if c.is_whitespace() {
                    end = i + c.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            tokens.push(&s[start..end]);
        } else {
            // Single punctuation / symbol character (including multi-byte Unicode).
            chars.next();
            tokens.push(&s[start..start + ch.len_utf8()]);
        }
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_alignment() {
        let equal = |old: Range<usize>, new: Range<usize>| DiffOp::Equal {
            old_range: old,
            new_range: new,
        };
        let replace = |old: Range<usize>, new: Range<usize>| DiffOp::Replace {
            old_range: old,
            new_range: new,
        };
        let delete = |old_range| DiffOp::Delete { old_range };
        let insert = |new_range| DiffOp::Insert { new_range };

        let covers = |ops: &[DiffOp], old_lines, new_lines| {
            Alignment::new(ops, old_lines, new_lines).is_some()
        };

        // Every op kind, tiling both sides.
        let ops = [
            equal(0..2, 0..2),
            delete(2..3),
            equal(3..4, 2..3),
            insert(3..5),
            replace(4..6, 5..6),
        ];
        let run = |old, new, equal| Run { old, new, equal };
        assert_eq!(
            Alignment::new(&ops, 6, 6).expect("the ops cover").runs(),
            [
                run(0..2, 0..2, true),
                run(2..3, 2..2, false),
                run(3..4, 2..3, true),
                run(4..4, 3..5, false),
                run(4..6, 5..6, false),
            ]
        );
        // Lines the ops stop short of, or run past.
        assert!(!covers(&ops, 7, 6));
        assert!(!covers(&ops, 6, 7));
        assert!(!covers(&ops, 5, 6));

        assert!(covers(&[], 0, 0));
        assert!(!covers(&[], 1, 0));
        assert!(!covers(&[], 0, 1));
        assert!(covers(&[insert(0..3)], 0, 3));
        assert!(covers(&[delete(0..3)], 3, 0));

        // A gap, an overlap and a late start, on either side.
        assert!(!covers(&[equal(0..1, 0..1), delete(2..3)], 3, 1));
        assert!(!covers(&[equal(0..2, 0..2), delete(1..3)], 3, 2));
        assert!(!covers(&[equal(1..2, 1..2)], 2, 2));
        assert!(!covers(&[equal(0..1, 0..1), insert(2..3)], 1, 3));
        assert!(!covers(&[insert(0..2), insert(1..3)], 0, 3));
        // An equal run must pair its lines one to one.
        assert!(!covers(&[equal(0..2, 0..1)], 2, 1));
        // Out of order.
        assert!(!covers(&[delete(1..2), equal(0..1, 0..1)], 2, 1));
        // An inverted range cannot stand in for a shorter side.
        let inverted = Range { start: 3, end: 1 };
        assert!(!covers(&[delete(0..3), delete(inverted)], 1, 0));
    }

    #[test]
    fn test_identical_texts() {
        let diff = diff_lines("hello\nworld\n", "hello\nworld\n");
        assert_eq!(diff.ops.len(), 1);
        assert_eq!(
            diff.ops[0],
            DiffOp::Equal {
                old_range: 0..2,
                new_range: 0..2,
            }
        );
    }

    #[test]
    fn test_single_line_change() {
        let diff = diff_lines("old line\n", "new line\n");
        assert_eq!(diff.ops.len(), 1);
        assert_eq!(
            diff.ops[0],
            DiffOp::Replace {
                old_range: 0..1,
                new_range: 0..1,
            }
        );
    }

    #[test]
    fn test_insertion() {
        let diff = diff_lines("a\nc\n", "a\nb\nc\n");
        assert_eq!(diff.ops.len(), 3);
        assert_eq!(
            diff.ops[0],
            DiffOp::Equal {
                old_range: 0..1,
                new_range: 0..1,
            }
        );
        assert_eq!(diff.ops[1], DiffOp::Insert { new_range: 1..2 });
        assert_eq!(
            diff.ops[2],
            DiffOp::Equal {
                old_range: 1..2,
                new_range: 2..3,
            }
        );
    }

    #[test]
    fn test_deletion() {
        let diff = diff_lines("a\nb\nc\n", "a\nc\n");
        assert_eq!(diff.ops.len(), 3);
        assert_eq!(
            diff.ops[0],
            DiffOp::Equal {
                old_range: 0..1,
                new_range: 0..1,
            }
        );
        assert_eq!(diff.ops[1], DiffOp::Delete { old_range: 1..2 });
        assert_eq!(
            diff.ops[2],
            DiffOp::Equal {
                old_range: 2..3,
                new_range: 1..2,
            }
        );
    }

    #[test]
    fn test_all_new() {
        let diff = diff_lines("", "a\nb\n");
        assert_eq!(diff.ops.len(), 1);
        assert_eq!(diff.ops[0], DiffOp::Insert { new_range: 0..2 });
    }

    #[test]
    fn test_all_deleted() {
        let diff = diff_lines("a\nb\n", "");
        assert_eq!(diff.ops.len(), 1);
        assert_eq!(diff.ops[0], DiffOp::Delete { old_range: 0..2 });
    }

    #[test]
    fn test_multi_hunk() {
        let old = "a\nb\nc\nd\ne\n";
        let new = "a\nB\nc\nD\ne\n";
        let diff = diff_lines(old, new);
        // Should have: equal(a), replace(b->B), equal(c), replace(d->D), equal(e)
        assert_eq!(diff.ops.len(), 5);
    }

    /// The text `diff_inline` marks as deleted from `old` and inserted into `new`.
    fn changed<'a>(old: &'a str, new: &'a str) -> [Vec<&'a str>; 2] {
        let (deleted, inserted) = diff_inline(old, new);
        let words = |line: &'a str, ranges: Vec<Range<usize>>| {
            ranges.into_iter().map(|r| &line[r]).collect::<Vec<_>>()
        };
        [words(old, deleted), words(new, inserted)]
    }

    const NONE: Vec<&str> = Vec::new();

    #[test]
    fn test_inline_diff_word_change() {
        assert_eq!(
            changed("hello world", "hello earth"),
            [vec!["world"], vec!["earth"]]
        );
    }

    #[test]
    fn test_inline_diff_identical() {
        assert_eq!(changed("same text", "same text"), [NONE, NONE]);
    }

    #[test]
    fn test_inline_diff_completely_different() {
        // Lines with no similarity get no inline ranges (min_ratio guard).
        assert_eq!(changed("aaa", "zzz"), [NONE, NONE]);
    }

    #[test]
    fn test_inline_diff_skips_very_long_lines() {
        // Minified-style lines skip inline diffing (length guard).
        let old = "x=1;".repeat(300);
        let new = format!("{old}y=2;");
        assert_eq!(changed(&old, &new), [NONE, NONE]);
    }

    #[test]
    fn test_inline_diff_offsets_past_equal_tokens() {
        assert_eq!(
            changed("foo bar baz qux", "foo BAR baz QUX!"),
            [vec!["bar", "qux"], vec!["BAR", "QUX", "!"]]
        );
    }

    #[test]
    fn test_inline_diff_word_boundary() {
        // Only "arg" vs "args" should differ, not "foo(arg:" as a whole.
        assert_eq!(
            changed("def foo(arg: str):", "def foo(args: str):"),
            [vec!["arg"], vec!["args"]]
        );
    }

    #[test]
    fn test_inline_diff_function_arg() {
        assert_eq!(
            changed("print(arg)", "print(args)"),
            [vec!["arg"], vec!["args"]]
        );
    }

    #[test]
    fn test_inline_diff_dotted_path() {
        assert_eq!(
            changed("print(os.environ)", "print(os.sys)"),
            [vec!["environ"], vec!["sys"]]
        );
    }

    #[test]
    fn test_empty_vs_empty() {
        let diff = diff_lines("", "");
        assert_eq!(diff.ops, []);
    }

    #[test]
    fn test_diff_stat_mixed() {
        let old = "a\nb\nc\nd\n";
        let new = "a\nB\nC\nd\ne\n";
        let diff = diff_lines(old, new);
        let stat = diff_stat(&diff.ops);
        // b,c replaced by B,C (2 deleted, 2 added) + e inserted (1 added)
        assert_eq!(stat.deleted, 2);
        assert_eq!(stat.added, 3);
    }

    #[test]
    fn test_diff_stat_identical() {
        let text = "a\nb\nc\n";
        let stat = diff_stat(&diff_lines(text, text).ops);
        assert_eq!(stat.added, 0);
        assert_eq!(stat.deleted, 0);
    }

    #[test]
    fn test_tokenize_multibyte_utf8() {
        let tokens = tokenize("café_résumé + λ");
        assert_eq!(tokens, vec!["café_résumé", " ", "+", " ", "λ"]);
    }

    #[test]
    fn test_tokenize_cjk() {
        let tokens = tokenize("hello世界");
        assert_eq!(tokens, vec!["hello世界"]);
    }
}
