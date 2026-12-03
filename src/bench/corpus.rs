//! Deterministic PR-shaped corpus generator for the bench suite.
//!
//! Produces a left/right directory pair mixing languages, file sizes, change
//! kinds, and edit shapes, plus a ground-truth rename manifest so rename
//! detection can be scored for precision/recall, not just speed.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

// Corpus shape at scale 1; counts multiply by `--scale`.
const MODIFIED: usize = 18;
const EXACT_RENAMES: usize = 6;
const NEAR_RENAMES: usize = 6;
const DELETED: usize = 8;
const ADDED: usize = 8;
/// Of the deleted/added files, this many of each share a line count
/// (adversarial for size-based rename pre-filters).
const SAME_SIZE: usize = 3;
const SAME_SIZE_LINES: usize = 300;
const BINARY: usize = 1;
/// The generated corpus's size guard, pinned so the oversized file below stays
/// oversized whatever the app default.
const MAX_DIFF_LINES: usize = 4_000;
/// Above `MAX_DIFF_LINES`, to exercise the size-guard path.
const HUGE_LINES: usize = 4_500;
/// Minified single-line files (per scale): stresses per-line costs
/// (fancy-regex highlighting, inline word diff) rather than line counts.
const MINIFIED: usize = 1;
const MINIFIED_LINE_BYTES: usize = 64 * 1024;
/// Edit percentage applied to modified files.
const MODIFIED_EDIT_PCT: usize = 12;

const SIZES: &[usize] = &[40, 100, 250, 600, 1_200];
const DIRS: &[&str] = &[
    "src",
    "src/core",
    "src/util",
    "pkg/api",
    "pkg/model",
    "docs",
    "config",
    "tests",
];
const WORDS: &[&str] = &[
    "config", "buffer", "index", "handler", "state", "parse", "cache", "token", "render", "widget",
    "stream", "worker", "result", "value", "entry", "batch", "layout", "cursor", "anchor",
    "segment",
];

pub struct Corpus {
    pub left: PathBuf,
    pub right: PathBuf,
    /// Ground-truth renames as (old, new) relative paths; `None` for
    /// external corpora passed via `--left/--right`.
    pub renames: Option<Vec<(PathBuf, PathBuf)>>,
    /// Ground-truth edit shape per two-sided pair, keyed by the new-side
    /// relative path; `None` for external corpora.
    pub shapes: Option<Vec<(PathBuf, &'static str)>>,
    /// `max_diff_lines` to run under: the app default for external corpora.
    pub max_diff_lines: usize,
}

impl Corpus {
    pub fn external(left: PathBuf, right: PathBuf) -> Self {
        Self {
            left,
            right,
            renames: None,
            shapes: None,
            max_diff_lines: crate::domain::settings::Settings::default()
                .behavior
                .max_diff_lines,
        }
    }
}

/// xorshift64* — deterministic, avoids a rand dependency.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn word(&mut self) -> &'static str {
        WORDS[self.below(WORDS.len())]
    }

    /// Random identifier unique enough to keep unrelated files dissimilar.
    fn ident(&mut self) -> String {
        let w = self.word();
        let tag = self.next() & 0xffff;
        format!("{w}_{tag:x}")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    Go,
    Markdown,
    Yaml,
    Json,
}

const LANG_CYCLE: &[Lang] = &[
    Lang::Rust,
    Lang::Go,
    Lang::Rust,
    Lang::Markdown,
    Lang::Yaml,
    Lang::Rust,
    Lang::Go,
    Lang::Json,
];

impl Lang {
    fn ext(self) -> &'static str {
        match self {
            Self::Rust => "rs",
            Self::Go => "go",
            Self::Markdown => "md",
            Self::Yaml => "yaml",
            Self::Json => "json",
        }
    }
}

fn type_name(rng: &mut Rng) -> String {
    let w = rng.word();
    let tag = rng.next() & 0xfff;
    let mut chars = w.chars();
    let head = chars.next().unwrap_or('X').to_ascii_uppercase();
    format!("{head}{}{tag:x}", chars.as_str())
}

/// One plausible statement line at the given indentation.
/// Brace-free so generated blocks stay balanced.
fn statement(lang: Lang, rng: &mut Rng, indent: &str) -> String {
    let a = rng.ident();
    let b = rng.ident();
    let c = rng.word();
    match lang {
        Lang::Rust => match rng.below(4) {
            0 => format!("{indent}let {a} = {b}.{c}();"),
            1 => format!("{indent}{a}.push({b});"),
            2 => format!("{indent}let {a} = {b} + {c}.len();"),
            _ => format!("{indent}{a}.insert({b}, {c});"),
        },
        Lang::Go => match rng.below(3) {
            0 => format!("{indent}{a} := {b}.{c}()"),
            1 => format!("{indent}{a} = append({a}, {b})"),
            _ => format!("{indent}return {a}.{c}({b})"),
        },
        Lang::Markdown => format!("{indent}The {a} maps each {b} onto the shared {c} table."),
        Lang::Yaml => format!("{indent}{a}: {b}"),
        Lang::Json => format!("{indent}\"{a}\": \"{b}\","),
    }
}

fn push_block(lang: Lang, rng: &mut Rng, out: &mut Vec<String>) {
    match lang {
        Lang::Rust => match rng.below(3) {
            0 => {
                out.push(format!("pub struct {} {{", type_name(rng)));
                for _ in 0..2 + rng.below(4) {
                    out.push(format!("    pub {}: u32,", rng.ident()));
                }
                out.push("}".to_string());
            }
            1 => {
                out.push(format!(
                    "pub fn {}({}: &{}) -> usize {{",
                    rng.ident(),
                    rng.word(),
                    type_name(rng)
                ));
                for _ in 0..3 + rng.below(6) {
                    out.push(statement(lang, rng, "    "));
                }
                out.push(format!("    {}", rng.ident()));
                out.push("}".to_string());
            }
            _ => {
                out.push(format!("pub enum {} {{", type_name(rng)));
                for _ in 0..2 + rng.below(3) {
                    out.push(format!("    {},", type_name(rng)));
                }
                out.push("}".to_string());
            }
        },
        Lang::Go => {
            if rng.below(2) == 0 {
                out.push(format!("type {} struct {{", type_name(rng)));
                for _ in 0..2 + rng.below(4) {
                    out.push(format!("\t{} int", rng.ident()));
                }
                out.push("}".to_string());
            } else {
                out.push(format!(
                    "func {}({} *{}) int {{",
                    rng.ident(),
                    rng.word(),
                    type_name(rng)
                ));
                for _ in 0..3 + rng.below(6) {
                    out.push(statement(lang, rng, "\t"));
                }
                out.push("}".to_string());
            }
        }
        Lang::Markdown => {
            out.push(format!("## {} {}", type_name(rng), rng.word()));
            out.push(String::new());
            for _ in 0..2 + rng.below(4) {
                out.push(statement(lang, rng, ""));
            }
            out.push(String::new());
            for _ in 0..=rng.below(3) {
                out.push(format!("- {} handles the {}", rng.ident(), rng.word()));
            }
        }
        Lang::Yaml => {
            out.push(format!("{}:", rng.ident()));
            for _ in 0..2 + rng.below(4) {
                out.push(statement(lang, rng, "  "));
            }
            for _ in 0..rng.below(3) {
                out.push(format!("  - {}", rng.ident()));
            }
        }
        Lang::Json => {
            out.push(format!("  \"{}\": {{", rng.ident()));
            for _ in 0..2 + rng.below(4) {
                out.push(statement(lang, rng, "    "));
            }
            out.push("  },".to_string());
        }
    }
    out.push(String::new());
}

fn gen_file(lang: Lang, rng: &mut Rng, target_lines: usize) -> Vec<String> {
    let mut out = Vec::with_capacity(target_lines + 16);
    if lang == Lang::Json {
        out.push("{".to_string());
    }
    while out.len() < target_lines {
        push_block(lang, rng, &mut out);
    }
    if lang == Lang::Json {
        out.push("}".to_string());
    }
    out
}

/// Where a modified file's edits land.
///
/// Uniformly scattered edits are not what review diffs look like: ~50
/// independent runs over a file put the first change ~2% in, so every pair
/// has a negligible unchanged prefix. Real edits cluster into a few regions,
/// leaving long untouched runs — which fold collapsing, hunk extraction and
/// any per-pair work that reuses the common prefix all depend on. The cycle
/// keeps the scattered and header shapes for pessimal coverage.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EditShape {
    /// Edits spread uniformly over the whole file.
    Scattered,
    /// One to three contiguous regions.
    Clustered,
    /// New blocks appended at the end (changelogs, lockfiles, fixtures).
    Appended,
    /// Edits confined to the top (imports, headers).
    Header,
    /// One inserted line near the top that opens a construct the grammar
    /// keeps open to end of file (block comment, code fence, string). The
    /// diff is a long equal suffix, but the parse state never re-converges,
    /// so anything that shares work across equal runs gets nothing here.
    Divergent,
}

impl EditShape {
    fn label(self) -> &'static str {
        match self {
            Self::Scattered => "scattered",
            Self::Clustered => "clustered",
            Self::Appended => "appended",
            Self::Header => "header",
            Self::Divergent => "divergent",
        }
    }
}

const SHAPE_CYCLE: &[EditShape] = &[
    EditShape::Clustered,
    EditShape::Clustered,
    EditShape::Appended,
    EditShape::Scattered,
    EditShape::Clustered,
    EditShape::Header,
    EditShape::Clustered,
    EditShape::Appended,
    EditShape::Divergent,
];

/// A line that opens a construct without closing it.
fn opener(lang: Lang, rng: &mut Rng) -> String {
    let a = rng.ident();
    match lang {
        Lang::Rust | Lang::Go => format!("/* {a}"),
        Lang::Markdown => "```".to_string(),
        Lang::Yaml => format!("{a}: \"{}", rng.word()),
        Lang::Json => format!("  \"{a}\": \"{}", rng.word()),
    }
}

/// Apply one contiguous run of edits at `pos` as replace, delete, or insert.
fn edit_run(lines: &mut Vec<String>, lang: Lang, rng: &mut Rng, pos: usize, run: usize) {
    match rng.below(3) {
        0 => {
            for line in lines.iter_mut().skip(pos).take(run) {
                let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
                *line = statement(lang, rng, &indent);
            }
        }
        1 => {
            lines.drain(pos..(pos + run).min(lines.len()));
        }
        _ => {
            for _ in 0..run {
                lines.insert(pos, statement(lang, rng, "    "));
            }
        }
    }
}

/// Apply roughly `pct`% line edits in short runs of replace/insert/delete,
/// spread uniformly over the file.
fn mutate(lines: &mut Vec<String>, lang: Lang, rng: &mut Rng, pct: usize) {
    let target = (lines.len() * pct / 100).max(1);
    let mut edited = 0;
    while edited < target && !lines.is_empty() {
        let pos = rng.below(lines.len());
        let run = (1 + rng.below(3))
            .min(lines.len() - pos)
            .min(target - edited + 1);
        edit_run(lines, lang, rng, pos, run);
        edited += run;
    }
}

/// Apply roughly `pct`% line edits distributed according to `shape`.
fn mutate_shaped(lines: &mut Vec<String>, lang: Lang, rng: &mut Rng, pct: usize, shape: EditShape) {
    if lines.is_empty() {
        return;
    }
    let target = (lines.len() * pct / 100).max(1);
    match shape {
        EditShape::Scattered => mutate(lines, lang, rng, pct),
        EditShape::Clustered => {
            let hunks = 1 + rng.below(3);
            let per = (target / hunks).max(1);
            // One anchor per equal slice of the file, applied back to front so
            // earlier anchors stay valid as later edits shift the line count.
            let mut anchors: Vec<usize> = (0..hunks)
                .map(|h| {
                    let lo = lines.len() * h / hunks;
                    let hi = (lines.len() * (h + 1) / hunks).max(lo + 1);
                    lo + rng.below(hi - lo)
                })
                .collect();
            anchors.sort_unstable();
            for &pos in anchors.iter().rev() {
                let run = per.min(lines.len().saturating_sub(pos)).max(1);
                edit_run(lines, lang, rng, pos, run);
            }
        }
        EditShape::Appended => {
            let mut block = Vec::new();
            while block.len() < target {
                push_block(lang, rng, &mut block);
            }
            // JSON closes with a brace; append inside it to stay parseable.
            let at = if lang == Lang::Json {
                lines.len().saturating_sub(1)
            } else {
                lines.len()
            };
            lines.splice(at..at, block);
        }
        EditShape::Header => {
            let head = (lines.len() / 10).max(1);
            let mut edited = 0;
            while edited < target.min(head) && !lines.is_empty() {
                let pos = rng.below(head.min(lines.len()));
                let run = (1 + rng.below(3))
                    .min(lines.len().saturating_sub(pos))
                    .max(1);
                edit_run(lines, lang, rng, pos, run);
                edited += run;
            }
        }
        EditShape::Divergent => {
            let head = (lines.len() / 10).max(1);
            // Past line 0 so JSON keeps its opening brace.
            let pos = (1 + rng.below(head)).min(lines.len());
            lines.insert(pos, opener(lang, rng));
        }
    }
}

/// One dense minified-JS-style line of ~`MINIFIED_LINE_BYTES`.
fn gen_minified_line(rng: &mut Rng) -> String {
    use std::fmt::Write;
    let mut line = String::with_capacity(MINIFIED_LINE_BYTES + 64);
    while line.len() < MINIFIED_LINE_BYTES {
        let a = rng.ident();
        let b = rng.ident();
        let c = rng.word();
        let _ = write!(line, "var {a}={{{b}:function(e){{return e.{c}}}}};");
    }
    line
}

fn write_lines(path: &Path, lines: &[String]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut content = lines.join("\n");
    content.push('\n');
    fs::write(path, content)
}

fn write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)
}

struct Namer {
    file_no: usize,
}

impl Namer {
    fn path(&mut self, rng: &mut Rng, lang: Lang) -> PathBuf {
        let dir = DIRS[rng.below(DIRS.len())];
        let word = rng.word();
        let no = self.file_no;
        self.file_no += 1;
        PathBuf::from(dir).join(format!("{word}_{no:03}.{}", lang.ext()))
    }
}

pub fn generate(scale: usize, seed: u64) -> io::Result<Corpus> {
    let root = std::env::temp_dir().join(format!("revisa-bench-s{scale}-{seed:x}"));
    if root.exists() {
        fs::remove_dir_all(&root)?;
    }
    let left = root.join("left");
    let right = root.join("right");
    let mut rng = Rng::new(seed);
    let mut namer = Namer { file_no: 0 };
    let mut renames = Vec::new();
    let mut shapes = Vec::new();

    let lang_at = |i: usize| LANG_CYCLE[i % LANG_CYCLE.len()];
    let size_at = |i: usize| SIZES[i % SIZES.len()];
    let shape_at = |i: usize| SHAPE_CYCLE[i % SHAPE_CYCLE.len()];

    for i in 0..MODIFIED * scale {
        let lang = lang_at(i);
        let path = namer.path(&mut rng, lang);
        let base = gen_file(lang, &mut rng, size_at(i));
        write_lines(&left.join(&path), &base)?;
        let mut edited = base.clone();
        let shape = shape_at(i);
        mutate_shaped(&mut edited, lang, &mut rng, MODIFIED_EDIT_PCT, shape);
        write_lines(&right.join(&path), &edited)?;
        shapes.push((path, shape.label()));
    }

    for i in 0..EXACT_RENAMES * scale {
        let lang = lang_at(i + 1);
        let old = namer.path(&mut rng, lang);
        let new = namer.path(&mut rng, lang);
        let base = gen_file(lang, &mut rng, size_at(i));
        write_lines(&left.join(&old), &base)?;
        write_lines(&right.join(&new), &base)?;
        shapes.push((new.clone(), "identical"));
        renames.push((old, new));
    }

    for i in 0..NEAR_RENAMES * scale {
        let lang = lang_at(i + 2);
        let old = namer.path(&mut rng, lang);
        let new = namer.path(&mut rng, lang);
        let base = gen_file(lang, &mut rng, size_at(i));
        write_lines(&left.join(&old), &base)?;
        let mut edited = base.clone();
        let pct = if i % 2 == 0 { 10 } else { 30 };
        // Scattered on purpose: it is the adversarial shape for the line-hash
        // similarity bounds that gate inexact rename detection.
        mutate(&mut edited, lang, &mut rng, pct);
        write_lines(&right.join(&new), &edited)?;
        shapes.push((new.clone(), EditShape::Scattered.label()));
        renames.push((old, new));
    }

    for i in 0..DELETED * scale {
        let lang = lang_at(i);
        let path = namer.path(&mut rng, lang);
        let lines = if i < SAME_SIZE * scale {
            SAME_SIZE_LINES
        } else {
            size_at(i)
        };
        write_lines(&left.join(&path), &gen_file(lang, &mut rng, lines))?;
    }

    for i in 0..ADDED * scale {
        let lang = lang_at(i + 3);
        let path = namer.path(&mut rng, lang);
        let lines = if i < SAME_SIZE * scale {
            SAME_SIZE_LINES
        } else {
            size_at(i)
        };
        write_lines(&right.join(&path), &gen_file(lang, &mut rng, lines))?;
    }

    for _ in 0..BINARY * scale {
        let path = namer.path(&mut rng, Lang::Rust).with_extension("bin");
        let mut old = vec![0u8; 4096];
        for b in &mut old {
            *b = (rng.next() & 0xff) as u8;
        }
        let mut new = old.clone();
        new[100] ^= 0xff;
        new[2000] ^= 0xff;
        write_bytes(&left.join(&path), &old)?;
        write_bytes(&right.join(&path), &new)?;
    }

    for _ in 0..scale {
        let path = namer.path(&mut rng, Lang::Rust);
        let base = gen_file(Lang::Rust, &mut rng, HUGE_LINES);
        write_lines(&left.join(&path), &base)?;
        let mut edited = base.clone();
        mutate(&mut edited, Lang::Rust, &mut rng, 5);
        write_lines(&right.join(&path), &edited)?;
        shapes.push((path, EditShape::Scattered.label()));
    }

    for _ in 0..MINIFIED * scale {
        let path = namer.path(&mut rng, Lang::Json).with_extension("js");
        let base = vec![gen_minified_line(&mut rng)];
        write_lines(&left.join(&path), &base)?;
        // Change the tail so the pair diffs as one modified (huge) line pair.
        let edited = vec![format!("{}var {}=1;", base[0], rng.ident())];
        write_lines(&right.join(&path), &edited)?;
        shapes.push((path, "minified"));
    }

    let manifest: Vec<String> = renames
        .iter()
        .map(|(o, n)| format!("{}\t{}", o.display(), n.display()))
        .collect();
    write_lines(&root.join("ground-truth.txt"), &manifest)?;

    Ok(Corpus {
        left,
        right,
        renames: Some(renames),
        shapes: Some(shapes),
        max_diff_lines: MAX_DIFF_LINES,
    })
}
