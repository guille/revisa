use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::Path;

/// A node in the file tree. Either a directory (with children) or a file (leaf).
#[derive(Debug)]
enum TreeNode {
    Dir {
        /// Directory name (just the component, not full path).
        name: OsString,
        /// Children sorted by name, with directories and files interleaved.
        children: Vec<TreeNode>,
        /// Whether this directory is expanded in the UI.
        expanded: bool,
    },
    File {
        /// File name (just the component).
        name: OsString,
        /// Index into the flat `file_pairs` list.
        file_idx: usize,
    },
}

/// A flattened entry for rendering — one per visible row in the sidebar.
#[derive(Debug, Clone, PartialEq)]
pub struct FlatEntry {
    /// Indentation depth (0 = root level).
    pub depth: usize,
    /// The content of this row.
    pub kind: FlatEntryKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FlatEntryKind {
    Dir(FlatDir),
    File {
        /// File name (just the basename).
        name: String,
        /// Index into `file_pairs`.
        file_idx: usize,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct FlatDir {
    /// Directory name.
    pub name: String,
    /// Child indices from the root, for [`FileTree::toggle_dir`].
    pub path: Vec<usize>,
    pub expanded: bool,
    /// Full relative directory path (e.g. "src/ui").
    pub dir_path: std::path::PathBuf,
}

/// The sidebar's tree, which files are excluded, and the rows those produce.
/// Every mutator rebuilds the rows, so they cannot go stale.
#[derive(Debug)]
pub struct FileTree {
    roots: Vec<TreeNode>,
    excluded: Vec<bool>,
    rows: Vec<FlatEntry>,
    /// Every file in display order, collapsed or excluded alike.
    order: Vec<usize>,
}

impl FileTree {
    /// File `i` is the `i`-th path.
    pub fn new<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Self {
        let paths: Vec<&Path> = paths.into_iter().collect();
        let roots = build_tree(&paths);
        let excluded = vec![false; paths.len()];
        let rows = flatten_tree(&roots, &excluded);
        let mut order = Vec::with_capacity(paths.len());
        collect_files(&roots, &mut order);
        Self {
            roots,
            excluded,
            rows,
            order,
        }
    }

    /// Expanded, non-excluded entries in display order.
    pub fn rows(&self) -> &[FlatEntry] {
        &self.rows
    }

    pub fn is_excluded(&self, file_idx: usize) -> bool {
        self.excluded[file_idx]
    }

    /// Every file in display order, collapsed or excluded alike.
    pub fn display_order(&self) -> impl Iterator<Item = usize> + '_ {
        self.order.iter().copied()
    }

    /// Non-excluded files in display order, inside collapsed dirs too.
    pub fn files(&self) -> impl Iterator<Item = usize> + '_ {
        self.shown(&self.order)
    }

    /// `file`'s place among the non-excluded files in display order, from 0.
    pub fn place(&self, file: usize) -> Option<usize> {
        self.files().position(|f| f == file)
    }

    /// Non-excluded files below `file` in display order, then from the top.
    pub fn files_after(&self, file: usize) -> impl Iterator<Item = usize> + '_ {
        let (before, after) = self.around(file);
        self.shown(after).chain(self.shown(before))
    }

    /// Non-excluded files above `file` in display order, then from the bottom.
    pub fn files_before(&self, file: usize) -> impl Iterator<Item = usize> + '_ {
        let (before, after) = self.around(file);
        self.shown(before).rev().chain(self.shown(after).rev())
    }

    /// The files before and after `file` in display order; none either side
    /// of a file the tree doesn't hold.
    fn around(&self, file: usize) -> (&[usize], &[usize]) {
        match self.order.iter().position(|&f| f == file) {
            Some(place) => (&self.order[..place], &self.order[place + 1..]),
            None => (&[], &[]),
        }
    }

    fn shown<'a>(&'a self, files: &'a [usize]) -> impl DoubleEndedIterator<Item = usize> + 'a {
        files.iter().copied().filter(|&f| !self.excluded[f])
    }

    /// Collapse or expand the directory at `path` (child indices from the root).
    pub fn toggle_dir(&mut self, path: &[usize]) {
        toggle_dir(&mut self.roots, path);
        self.rebuild();
    }

    /// Exclude `files`; returns the ones that were not excluded already.
    pub fn exclude(&mut self, files: impl IntoIterator<Item = usize>) -> Vec<usize> {
        let newly: Vec<usize> = files
            .into_iter()
            .filter(|&i| !std::mem::replace(&mut self.excluded[i], true))
            .collect();
        self.rebuild();
        newly
    }

    fn rebuild(&mut self) {
        self.rows = flatten_tree(&self.roots, &self.excluded);
    }
}

/// BTreeMap key: children sort by name, directories and files interleaved.
/// A file sorts after a directory with the same name (`is_file`: false < true).
/// Names stay `OsString` so paths that differ only in non-UTF-8 bytes stay apart.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct TreeKey {
    name: OsString,
    is_file: bool,
}

/// Intermediate builder for constructing the tree.
enum DirBuilder {
    Dir(BTreeMap<TreeKey, DirBuilder>),
    Leaf(usize),
}

/// Build a tree from flat file paths.
/// Each path component becomes a directory node; the final component is a file leaf.
fn build_tree(paths: &[&Path]) -> Vec<TreeNode> {
    let mut root: BTreeMap<TreeKey, DirBuilder> = BTreeMap::new();
    for (file_idx, path) in paths.iter().enumerate() {
        let components: Vec<&OsStr> = path
            .components()
            .map(std::path::Component::as_os_str)
            .collect();
        if !components.is_empty() {
            insert_into_tree(&mut root, &components, file_idx);
        }
    }
    builder_to_nodes(root)
}

fn insert_into_tree(
    map: &mut BTreeMap<TreeKey, DirBuilder>,
    components: &[&OsStr],
    file_idx: usize,
) {
    let key = TreeKey {
        name: components[0].to_owned(),
        is_file: components.len() == 1,
    };
    if key.is_file {
        map.insert(key, DirBuilder::Leaf(file_idx));
    } else if let DirBuilder::Dir(children) = map
        .entry(key)
        .or_insert_with(|| DirBuilder::Dir(BTreeMap::new()))
    {
        insert_into_tree(children, &components[1..], file_idx);
    }
}

fn builder_to_nodes(map: BTreeMap<TreeKey, DirBuilder>) -> Vec<TreeNode> {
    map.into_iter()
        .map(|(key, builder)| match builder {
            DirBuilder::Dir(children) => TreeNode::Dir {
                name: key.name,
                children: builder_to_nodes(children),
                expanded: true,
            },
            DirBuilder::Leaf(file_idx) => TreeNode::File {
                name: key.name,
                file_idx,
            },
        })
        .collect()
}

/// The rows to render: a file shows unless excluded; a dir shows if it holds
/// a file that shows, and lists its contents only when expanded.
fn flatten_tree(roots: &[TreeNode], excluded: &[bool]) -> Vec<FlatEntry> {
    let mut result = Vec::new();
    flatten_recursive(
        roots,
        excluded,
        0,
        &mut Vec::new(),
        &mut std::path::PathBuf::new(),
        &mut result,
    );
    result
}

fn any_shown(nodes: &[TreeNode], excluded: &[bool]) -> bool {
    nodes.iter().any(|node| match node {
        TreeNode::Dir { children, .. } => any_shown(children, excluded),
        TreeNode::File { file_idx, .. } => !excluded[*file_idx],
    })
}

fn flatten_recursive(
    nodes: &[TreeNode],
    excluded: &[bool],
    depth: usize,
    path: &mut Vec<usize>,
    dir_path: &mut std::path::PathBuf,
    result: &mut Vec<FlatEntry>,
) {
    for (i, node) in nodes.iter().enumerate() {
        path.push(i);
        match node {
            TreeNode::Dir {
                name,
                children,
                expanded,
            } if any_shown(children, excluded) => {
                dir_path.push(name);
                result.push(FlatEntry {
                    depth,
                    kind: FlatEntryKind::Dir(FlatDir {
                        name: name.to_string_lossy().into_owned(),
                        path: path.clone(),
                        expanded: *expanded,
                        dir_path: dir_path.clone(),
                    }),
                });
                if *expanded {
                    flatten_recursive(children, excluded, depth + 1, path, dir_path, result);
                }
                dir_path.pop();
            }
            TreeNode::Dir { .. } => {}
            TreeNode::File { name, file_idx } => {
                if !excluded[*file_idx] {
                    result.push(FlatEntry {
                        depth,
                        kind: FlatEntryKind::File {
                            name: name.to_string_lossy().into_owned(),
                            file_idx: *file_idx,
                        },
                    });
                }
            }
        }
        path.pop();
    }
}

fn collect_files(nodes: &[TreeNode], order: &mut Vec<usize>) {
    for node in nodes {
        match node {
            TreeNode::Dir { children, .. } => collect_files(children, order),
            TreeNode::File { file_idx, .. } => order.push(*file_idx),
        }
    }
}

/// Toggle the expanded state of a directory node at the given path.
fn toggle_dir(roots: &mut [TreeNode], path: &[usize]) {
    if path.is_empty() {
        return;
    }
    let mut nodes: &mut [TreeNode] = roots;
    for &idx in &path[..path.len() - 1] {
        if let Some(TreeNode::Dir { children, .. }) = nodes.get_mut(idx) {
            nodes = children;
        } else {
            return;
        }
    }
    if let Some(TreeNode::Dir { expanded, .. }) = nodes.get_mut(path[path.len() - 1]) {
        expanded.toggle();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_flat_files_at_root() {
        let paths: Vec<&Path> = vec![Path::new("a.rs"), Path::new("b.rs")];
        let tree = build_tree(&paths);
        assert_eq!(tree.len(), 2);
        assert!(matches!(&tree[0], TreeNode::File { name, file_idx: 0 } if name == "a.rs"));
        assert!(matches!(&tree[1], TreeNode::File { name, file_idx: 1 } if name == "b.rs"));
    }

    #[test]
    fn test_nested_dirs() {
        let paths: Vec<&Path> = vec![
            Path::new("src/main.rs"),
            Path::new("src/lib.rs"),
            Path::new("README.md"),
        ];
        let tree = build_tree(&paths);
        // Alphabetical: README.md, then src/
        assert_eq!(tree.len(), 2);
        assert!(matches!(&tree[0], TreeNode::File { name, file_idx: 2 } if name == "README.md"));
        assert!(matches!(&tree[1], TreeNode::Dir { name, .. } if name == "src"));

        if let TreeNode::Dir { children, .. } = &tree[1] {
            assert_eq!(children.len(), 2);
            assert!(
                matches!(&children[0], TreeNode::File { name, file_idx: 1 } if name == "lib.rs")
            );
            assert!(
                matches!(&children[1], TreeNode::File { name, file_idx: 0 } if name == "main.rs")
            );
        }
    }

    #[test]
    fn test_flatten_expanded() {
        let paths: Vec<&Path> = vec![Path::new("src/main.rs"), Path::new("README.md")];
        let tree = build_tree(&paths);
        let flat = flatten_tree(&tree, &[false; 2]);
        // Alphabetical: README.md (depth 0), src/ (depth 0), main.rs (depth 1)
        assert_eq!(flat.len(), 3);
        assert_eq!(flat[0].depth, 0);
        assert!(matches!(&flat[0].kind, FlatEntryKind::File { name, .. } if name == "README.md"));
        assert_eq!(flat[1].depth, 0);
        assert!(matches!(&flat[1].kind, FlatEntryKind::Dir(FlatDir { name, .. }) if name == "src"));
        assert_eq!(flat[2].depth, 1);
        assert!(matches!(&flat[2].kind, FlatEntryKind::File { name, .. } if name == "main.rs"));
    }

    #[test]
    fn test_flatten_collapsed() {
        let paths: Vec<&Path> = vec![Path::new("src/main.rs"), Path::new("README.md")];
        let mut tree = build_tree(&paths);
        // Collapse src/ (now at index 1 after README.md).
        toggle_dir(&mut tree, &[1]);
        let flat = flatten_tree(&tree, &[false; 2]);
        // Only: README.md, src/ (collapsed)
        assert_eq!(flat.len(), 2);
    }

    #[test]
    fn test_toggle_dir() {
        let paths: Vec<&Path> = vec![Path::new("src/a.rs")];
        let mut tree = build_tree(&paths);
        assert!(matches!(&tree[0], TreeNode::Dir { expanded: true, .. }));
        toggle_dir(&mut tree, &[0]);
        assert!(matches!(
            &tree[0],
            TreeNode::Dir {
                expanded: false,
                ..
            }
        ));
        toggle_dir(&mut tree, &[0]);
        assert!(matches!(&tree[0], TreeNode::Dir { expanded: true, .. }));
    }

    #[test]
    fn test_deeply_nested() {
        let paths: Vec<&Path> = vec![Path::new("a/b/c/d.rs")];
        let tree = build_tree(&paths);
        let flat = flatten_tree(&tree, &[false; 1]);
        // a/ (0), b/ (1), c/ (2), d.rs (3)
        assert_eq!(flat.len(), 4);
        assert_eq!(flat[3].depth, 3);
        assert!(matches!(
            &flat[3].kind,
            FlatEntryKind::File { file_idx: 0, .. }
        ));
    }

    #[test]
    fn test_empty_input() {
        let tree = build_tree(&[]);
        assert!(tree.is_empty());
        let flat = flatten_tree(&tree, &[]);
        assert_eq!(flat, []);
    }

    fn names(flat: &[FlatEntry]) -> Vec<&str> {
        flat.iter()
            .map(|e| match &e.kind {
                FlatEntryKind::Dir(FlatDir { name, .. }) | FlatEntryKind::File { name, .. } => {
                    name.as_str()
                }
            })
            .collect()
    }

    #[test]
    fn test_flatten_hides_excluded_files_and_emptied_dirs() {
        let paths: Vec<&Path> = vec![
            Path::new("src/ui/a.rs"),
            Path::new("src/b.rs"),
            Path::new("srcs/c.rs"),
        ];
        let tree = build_tree(&paths);
        // A dir whose files are all excluded goes; its parent stays for b.rs.
        assert_eq!(
            names(&flatten_tree(&tree, &[true, false, false])),
            ["src", "b.rs", "srcs", "c.rs"]
        );
        assert_eq!(
            names(&flatten_tree(&tree, &[true, true, false])),
            ["srcs", "c.rs"]
        );
        // A single excluded file loses its row, whatever excluded it.
        assert_eq!(
            names(&flatten_tree(&tree, &[false, true, false])),
            ["src", "ui", "a.rs", "srcs", "c.rs"]
        );
    }

    #[test]
    fn test_flatten_collapsed_dir_shows_while_it_has_files() {
        let paths: Vec<&Path> = vec![Path::new("a/x.rs"), Path::new("b/y.rs")];
        let mut tree = build_tree(&paths);
        toggle_dir(&mut tree, &[0]);
        toggle_dir(&mut tree, &[1]);
        assert_eq!(names(&flatten_tree(&tree, &[false, false])), ["a", "b"]);
        assert_eq!(names(&flatten_tree(&tree, &[true, false])), ["b"]);
    }

    /// The rows equal a fresh flatten after every mutator.
    #[test]
    fn file_tree_rows_follow_toggles_and_exclusions() {
        let paths = ["a.rs", "src/ui/b.rs", "src/c.rs", "tests/d.rs"].map(Path::new);
        let mut tree = FileTree::new(paths);
        let fresh = |t: &FileTree| flatten_tree(&t.roots, &t.excluded);
        assert_eq!(tree.rows(), fresh(&tree));
        tree.toggle_dir(&[1]);
        assert_eq!(tree.rows(), fresh(&tree));
        assert_eq!(names(tree.rows()), ["a.rs", "src", "tests", "d.rs"]);
        tree.toggle_dir(&[1]);
        assert_eq!(tree.exclude([1, 1]), [1]);
        assert_eq!(tree.exclude([1, 2]), [2]);
        assert_eq!(tree.rows(), fresh(&tree));
        assert_eq!(names(tree.rows()), ["a.rs", "tests", "d.rs"]);
        assert!(tree.is_excluded(1) && !tree.is_excluded(3));
    }

    #[test]
    fn files_follow_the_sidebar_not_the_indices() {
        // A rename keeps its old path's index: src/z.rs became src/a.rs.
        let mut tree = FileTree::new([
            Path::new("b.rs"),
            Path::new("src/m.rs"),
            Path::new("src/a.rs"),
            Path::new("foo"),
            Path::new("foo/x.rs"),
        ]);
        // A dir sorts before a file of the same name.
        let display = [0, 4, 3, 2, 1];
        assert_eq!(tree.files().collect::<Vec<_>>(), display);

        // Collapsing changes the rows, not the order.
        tree.toggle_dir(&[1]);
        assert_eq!(
            names(tree.rows()),
            ["b.rs", "foo", "foo", "src", "a.rs", "m.rs"]
        );
        assert_eq!(tree.files().collect::<Vec<_>>(), display);

        assert_eq!(tree.files_after(0).collect::<Vec<_>>(), [4, 3, 2, 1]);
        assert_eq!(tree.files_before(0).collect::<Vec<_>>(), [1, 2, 3, 4]);
        assert_eq!(tree.files_after(2).collect::<Vec<_>>(), [1, 0, 4, 3]);
        assert_eq!(tree.place(2), Some(3), "the rename is the 4th file shown");
        assert_eq!(tree.files_before(2).collect::<Vec<_>>(), [3, 4, 0, 1]);
    }

    #[test]
    fn files_skip_the_excluded() {
        let mut tree = FileTree::new([Path::new("a.rs"), Path::new("src/b.rs"), Path::new("z.rs")]);
        tree.exclude([1]);
        assert_eq!(tree.files().collect::<Vec<_>>(), [0, 2]);
        assert_eq!((tree.place(2), tree.place(1)), (Some(1), None));
        assert_eq!(tree.files_after(0).collect::<Vec<_>>(), [2]);
        assert_eq!(tree.files_before(0).collect::<Vec<_>>(), [2]);
        // An excluded file still has a place to walk from.
        assert_eq!(tree.files_after(1).collect::<Vec<_>>(), [2, 0]);
        assert_eq!(tree.files_before(1).collect::<Vec<_>>(), [0, 2]);
        assert_eq!(tree.files_after(3).count(), 0, "not a file in the tree");
    }

    #[test]
    fn non_utf8_names_keep_their_own_rows() {
        use std::os::unix::ffi::OsStrExt;
        fn path(bytes: &[u8]) -> &Path {
            Path::new(OsStr::from_bytes(bytes))
        }
        let tree = FileTree::new([
            path(b"dir/\xff.rs"),
            path(b"dir/\xfe.rs"),
            path(b"\xfd/a.rs"),
        ]);
        assert_eq!(
            names(tree.rows()),
            ["dir", "\u{fffd}.rs", "\u{fffd}.rs", "\u{fffd}", "a.rs"]
        );
        assert_eq!(tree.files().collect::<Vec<_>>(), [1, 0, 2]);
        // Excluding by the row's dir path must match the real bytes.
        let FlatEntryKind::Dir(dir) = &tree.rows()[3].kind else {
            panic!("a dir row");
        };
        assert_eq!(dir.dir_path, path(b"\xfd"));
    }
}
