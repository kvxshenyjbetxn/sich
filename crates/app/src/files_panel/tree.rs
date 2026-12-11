//! Pure model of the file tree of the "Files" tab: lazy per-directory listings, expansion state,
//! flattening into rows, and the ignore bookkeeping. No GPUI here; the view only renders it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub name: String,
    pub path: PathBuf,
    /// Follows symlinks (a symlink to a directory is a directory; a broken link is a file).
    pub is_dir: bool,
    pub is_symlink: bool,
    /// Ignored by Git: shown dimmed.
    pub ignored: bool,
}

/// What `list_dir` produces: the (limited) entries and how many were cut.
pub(crate) type Listing = (Vec<Entry>, usize);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DirState {
    Loading,
    Loaded { entries: Vec<Entry>, truncated: usize },
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    Entry { depth: usize, entry: Entry, expanded: bool },
    Loading { depth: usize },
    Error { depth: usize, message: String },
    Truncated { depth: usize, count: usize },
    /// An expanded directory without entries (never produced for the root).
    Empty { depth: usize },
}

#[derive(Clone, Debug)]
pub(crate) struct FileTree {
    pub root: PathBuf,
    pub dirs: HashMap<PathBuf, DirState>,
    /// Expanded directories below the root (the root itself is always open and never listed here).
    pub expanded: HashSet<PathBuf>,
}

/// Directories first, then files; each group by lowercase name, ties by the original name.
pub(crate) fn sort_entries(entries: &mut [Entry]) {
    entries.sort_by(|a, b| {
        (!a.is_dir, a.name.to_lowercase(), &a.name).cmp(&(!b.is_dir, b.name.to_lowercase(), &b.name))
    });
}

/// Lists one directory: skips `.git` (a directory, or a file in linked worktrees), shows other
/// dotfiles, sorts, and keeps the first `limit` entries (the second value is how many were cut).
pub(crate) fn list_dir(dir: &Path, limit: usize) -> Result<Listing, String> {
    let read = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    for item in read.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        if name == ".git" {
            continue;
        }
        let path = item.path();
        let Ok(kind) = item.file_type() else { continue };
        let is_symlink = kind.is_symlink();
        let is_dir = if is_symlink { std::fs::metadata(&path).map(|m| m.is_dir()).unwrap_or(false) } else { kind.is_dir() };
        entries.push(Entry { name, path, is_dir, is_symlink, ignored: false });
    }
    sort_entries(&mut entries);
    let truncated = entries.len().saturating_sub(limit);
    entries.truncate(limit);
    Ok((entries, truncated))
}

/// Whether two listings of a directory differ in what the user sees (names and kinds).
pub(crate) fn listing_changed(old: &[Entry], new: &[Entry]) -> bool {
    old.len() != new.len()
        || old.iter().zip(new).any(|(a, b)| a.name != b.name || a.is_dir != b.is_dir || a.is_symlink != b.is_symlink)
}

/// Whether a freshly read result differs from what the tree holds for that directory.
pub(crate) fn result_changed(old: Option<&DirState>, new: &Result<Listing, String>) -> bool {
    match (old, new) {
        (Some(DirState::Loaded { entries, truncated }), Ok((fresh, cut))) => listing_changed(entries, fresh) || truncated != cut,
        (Some(DirState::Error(a)), Err(b)) => a != b,
        _ => true,
    }
}

/// `path` relative to `root` for "Copy relative path" (OS separators); the root itself is ".".
pub(crate) fn relative_display(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) if rel.as_os_str().is_empty() => ".".to_owned(),
        Ok(rel) => rel.display().to_string(),
        Err(_) => path.display().to_string(),
    }
}

/// The path of `entry` for `Repo::ignored_paths`: relative to the repository root, forward
/// slashes, a trailing `/` for real directories (a symlink is a file to Git).
pub(crate) fn ignore_query(entry: &Entry, repo_root: &Path) -> Option<String> {
    let rel = entry.path.strip_prefix(repo_root).ok()?;
    let mut text = rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/");
    if text.is_empty() {
        return None;
    }
    if entry.is_dir && !entry.is_symlink {
        text.push('/');
    }
    Some(text)
}

/// The queries for all entries that can be expressed relative to the repository root.
pub(crate) fn ignore_queries(entries: &[Entry], repo_root: &Path) -> Vec<String> {
    entries.iter().filter_map(|e| ignore_query(e, repo_root)).collect()
}

/// Marks the entries whose query is in `ignored` (and clears the mark on the others).
pub(crate) fn apply_ignored(entries: &mut [Entry], repo_root: &Path, ignored: &HashSet<String>) {
    for entry in entries {
        entry.ignored = ignore_query(entry, repo_root).is_some_and(|q| ignored.contains(&q));
    }
}

/// Everything inside an ignored directory is ignored too.
pub(crate) fn mark_all_ignored(entries: &mut [Entry]) {
    for entry in entries {
        entry.ignored = true;
    }
}

impl FileTree {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root, dirs: HashMap::new(), expanded: HashSet::new() }
    }

    /// Flattens the tree depth-first. Rows of the root's own state (loading / error / empty) are
    /// not produced: the view shows those for the whole panel.
    pub(crate) fn visible_rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        if let Some(DirState::Loaded { entries, truncated }) = self.dirs.get(&self.root) {
            self.push_entries(entries, *truncated, 0, &mut rows);
        }
        rows
    }

    fn push_entries(&self, entries: &[Entry], truncated: usize, depth: usize, rows: &mut Vec<Row>) {
        for entry in entries {
            let expanded = entry.is_dir && self.expanded.contains(&entry.path);
            rows.push(Row::Entry { depth, entry: entry.clone(), expanded });
            if expanded {
                match self.dirs.get(&entry.path) {
                    None | Some(DirState::Loading) => rows.push(Row::Loading { depth: depth + 1 }),
                    Some(DirState::Error(message)) => rows.push(Row::Error { depth: depth + 1, message: message.clone() }),
                    Some(DirState::Loaded { entries, truncated }) if entries.is_empty() && *truncated == 0 => {
                        rows.push(Row::Empty { depth: depth + 1 })
                    }
                    Some(DirState::Loaded { entries, truncated }) => self.push_entries(entries, *truncated, depth + 1, rows),
                }
            }
        }
        if truncated > 0 {
            rows.push(Row::Truncated { depth, count: truncated });
        }
    }

    /// Expands or collapses `dir`. True when the directory now needs loading (it is expanded and
    /// has no listing yet, or the last attempt failed or never finished); it is marked `Loading` then.
    pub(crate) fn toggle(&mut self, dir: &Path) -> bool {
        if self.expanded.remove(dir) {
            return false;
        }
        self.expanded.insert(dir.to_path_buf());
        if matches!(self.dirs.get(dir), None | Some(DirState::Loading | DirState::Error(_))) {
            self.dirs.insert(dir.to_path_buf(), DirState::Loading);
            return true;
        }
        false
    }

    pub(crate) fn collapse_all(&mut self) {
        self.expanded.clear();
    }

    /// Stores a listing (or its failure). Subdirectories that are gone from the new listing, or
    /// became files, lose their state and that of all their descendants.
    pub(crate) fn set_listing(&mut self, dir: &Path, result: Result<Listing, String>) {
        match result {
            Ok((entries, truncated)) => {
                if let Some(DirState::Loaded { entries: old, .. }) = self.dirs.get(dir) {
                    let gone: Vec<PathBuf> = old
                        .iter()
                        .filter(|o| o.is_dir && !entries.iter().any(|n| n.is_dir && n.path == o.path))
                        .map(|o| o.path.clone())
                        .collect();
                    for path in gone {
                        self.forget(&path);
                    }
                }
                self.dirs.insert(dir.to_path_buf(), DirState::Loaded { entries, truncated });
            }
            Err(message) => {
                self.dirs.insert(dir.to_path_buf(), DirState::Error(message));
            }
        }
    }

    fn forget(&mut self, path: &Path) {
        self.expanded.retain(|p| !p.starts_with(path));
        self.dirs.retain(|p, _| !p.starts_with(path));
    }

    /// Whether the entries of `dir` are ignored without asking Git: the directory itself is.
    pub(crate) fn children_inherit_ignored(&self, dir: &Path) -> bool {
        let Some(parent) = dir.parent() else { return false };
        match self.dirs.get(parent) {
            Some(DirState::Loaded { entries, .. }) => entries.iter().any(|e| e.path == dir && e.ignored),
            _ => false,
        }
    }

    /// The directories to re-read on a refresh: the root plus every expanded directory that is
    /// reachable (all ancestors expanded) and was loaded (or failed, to retry).
    pub(crate) fn refresh_targets(&self) -> Vec<PathBuf> {
        let mut out = vec![self.root.clone()];
        self.collect_targets(&self.root, &mut out);
        out
    }

    fn collect_targets(&self, dir: &Path, out: &mut Vec<PathBuf>) {
        let Some(DirState::Loaded { entries, .. }) = self.dirs.get(dir) else { return };
        for entry in entries.iter().filter(|e| e.is_dir && self.expanded.contains(&e.path)) {
            if matches!(self.dirs.get(&entry.path), Some(DirState::Loaded { .. } | DirState::Error(_))) {
                out.push(entry.path.clone());
                self.collect_targets(&entry.path, out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(root: &Path, rel: &str, is_dir: bool) -> Entry {
        let path = rel.split('/').fold(root.to_path_buf(), |p, part| p.join(part));
        Entry { name: rel.rsplit('/').next().unwrap().to_owned(), path, is_dir, is_symlink: false, ignored: false }
    }

    fn loaded(entries: Vec<Entry>) -> Result<Listing, String> {
        Ok((entries, 0))
    }

    fn names(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                Row::Entry { depth, entry, expanded } => {
                    format!("{}{}{}", "  ".repeat(*depth), entry.name, if entry.is_dir { if *expanded { "/-" } else { "/+" } } else { "" })
                }
                Row::Loading { depth } => format!("{}<loading>", "  ".repeat(*depth)),
                Row::Error { depth, message } => format!("{}<error {message}>", "  ".repeat(*depth)),
                Row::Truncated { depth, count } => format!("{}<more {count}>", "  ".repeat(*depth)),
                Row::Empty { depth } => format!("{}<empty>", "  ".repeat(*depth)),
            })
            .collect()
    }

    fn sample() -> FileTree {
        let root = PathBuf::from("/r");
        let mut tree = FileTree::new(root.clone());
        tree.set_listing(&root, loaded(vec![entry(&root, "empty", true), entry(&root, "src", true), entry(&root, "a.txt", false)]));
        tree
    }

    #[test]
    fn sorting_puts_directories_first_then_case_insensitive_names() {
        let root = Path::new("/r");
        let mut v = vec![
            entry(root, "b.txt", false),
            entry(root, "Zed", true),
            entry(root, "a.txt", false),
            entry(root, "alpha", true),
            entry(root, "B.txt", false),
            entry(root, "A.txt", false),
        ];
        sort_entries(&mut v);
        let got: Vec<&str> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(got, ["alpha", "Zed", "A.txt", "a.txt", "B.txt", "b.txt"]);
    }

    #[test]
    fn root_children_are_flat_rows_and_an_unloaded_root_has_none() {
        let tree = sample();
        assert_eq!(names(&tree.visible_rows()), ["empty/+", "src/+", "a.txt"]);
        assert!(FileTree::new(PathBuf::from("/x")).visible_rows().is_empty());
        let mut loading = FileTree::new(PathBuf::from("/x"));
        loading.dirs.insert(PathBuf::from("/x"), DirState::Loading);
        assert!(loading.visible_rows().is_empty());
    }

    #[test]
    fn toggle_expands_marks_loading_and_asks_for_a_load_once() {
        let mut tree = sample();
        let src = PathBuf::from("/r/src");
        assert!(tree.toggle(&src));
        assert_eq!(tree.dirs.get(&src), Some(&DirState::Loading));
        assert_eq!(names(&tree.visible_rows()), ["empty/+", "src/-", "  <loading>", "a.txt"]);
        tree.set_listing(&src, loaded(vec![entry(Path::new("/r"), "src/main.rs", false)]));
        assert_eq!(names(&tree.visible_rows()), ["empty/+", "src/-", "  main.rs", "a.txt"]);
        // Collapse keeps the listing; expanding again does not reload.
        assert!(!tree.toggle(&src));
        assert!(!tree.toggle(&src));
        assert_eq!(names(&tree.visible_rows()), ["empty/+", "src/-", "  main.rs", "a.txt"]);
    }

    #[test]
    fn toggle_reloads_a_failed_directory() {
        let mut tree = sample();
        let src = PathBuf::from("/r/src");
        assert!(tree.toggle(&src));
        tree.set_listing(&src, Err("denied".into()));
        assert_eq!(names(&tree.visible_rows()), ["empty/+", "src/-", "  <error denied>", "a.txt"]);
        assert!(!tree.toggle(&src));
        assert!(tree.toggle(&src));
        assert_eq!(tree.dirs.get(&src), Some(&DirState::Loading));
    }

    #[test]
    fn toggle_reloads_a_load_that_never_finished() {
        let mut tree = sample();
        let src = PathBuf::from("/r/src");
        assert!(tree.toggle(&src));
        assert!(!tree.toggle(&src));
        assert!(tree.toggle(&src), "collapsed while loading, the stale Loading state must not stick");
    }

    #[test]
    fn empty_and_truncated_rows() {
        let mut tree = sample();
        let (empty, src) = (PathBuf::from("/r/empty"), PathBuf::from("/r/src"));
        tree.toggle(&empty);
        tree.set_listing(&empty, loaded(vec![]));
        tree.toggle(&src);
        tree.set_listing(&src, Ok((vec![entry(Path::new("/r"), "src/x.rs", false)], 7)));
        assert_eq!(names(&tree.visible_rows()), ["empty/-", "  <empty>", "src/-", "  x.rs", "  <more 7>", "a.txt"]);
        let root = tree.root.clone();
        tree.set_listing(&root, Ok((vec![entry(&root, "a.txt", false)], 3)));
        assert_eq!(names(&tree.visible_rows()), ["a.txt", "<more 3>"]);
        // An empty root gives no rows at all (the view says "empty folder").
        tree.set_listing(&root, loaded(vec![]));
        assert!(tree.visible_rows().is_empty());
    }

    #[test]
    fn collapse_all_keeps_only_the_root_open() {
        let mut tree = sample();
        tree.toggle(Path::new("/r/src"));
        tree.collapse_all();
        assert!(tree.expanded.is_empty());
        assert!(!tree.expanded.contains(Path::new("/r/src")));
        assert_eq!(names(&tree.visible_rows()), ["empty/+", "src/+", "a.txt"]);
    }

    #[test]
    fn a_vanished_directory_drops_its_state_recursively() {
        let root = PathBuf::from("/r");
        let mut tree = sample();
        let src = root.join("src");
        let deep = src.join("deep");
        tree.toggle(&src);
        tree.set_listing(&src, loaded(vec![entry(&root, "src/deep", true)]));
        tree.toggle(&deep);
        tree.set_listing(&deep, loaded(vec![entry(&root, "src/deep/f", false)]));
        assert!(tree.dirs.contains_key(&deep));
        tree.set_listing(&root, loaded(vec![entry(&root, "empty", true), entry(&root, "a.txt", false)]));
        assert!(tree.dirs.contains_key(&root) && !tree.dirs.contains_key(&src) && !tree.dirs.contains_key(&deep));
        assert!(!tree.expanded.contains(&src) && !tree.expanded.contains(&deep));
        // A sibling whose name merely shares a prefix is untouched.
        let mut tree = sample();
        let other = root.join("src2");
        tree.toggle(&other);
        tree.set_listing(&root, loaded(vec![entry(&root, "src2", true)]));
        assert!(tree.expanded.contains(&other));
    }

    #[test]
    fn a_directory_that_became_a_file_is_forgotten() {
        let root = PathBuf::from("/r");
        let mut tree = sample();
        let src = root.join("src");
        tree.toggle(&src);
        tree.set_listing(&src, loaded(vec![]));
        tree.set_listing(&root, loaded(vec![entry(&root, "src", false)]));
        assert!(!tree.dirs.contains_key(&src) && !tree.expanded.contains(&src));
    }

    #[test]
    fn refresh_targets_are_the_root_and_reachable_loaded_directories() {
        let root = PathBuf::from("/r");
        let mut tree = sample();
        assert_eq!(tree.refresh_targets(), [root.clone()]);
        let (src, deep) = (root.join("src"), root.join("src/deep"));
        tree.toggle(&src);
        assert_eq!(tree.refresh_targets(), [root.clone()], "still loading");
        tree.set_listing(&src, loaded(vec![entry(&root, "src/deep", true)]));
        tree.toggle(&deep);
        tree.set_listing(&deep, loaded(vec![]));
        assert_eq!(tree.refresh_targets(), [root.clone(), src.clone(), deep.clone()]);
        // Collapsing an ancestor makes the descendants unreachable even though they stay expanded.
        tree.toggle(&src);
        assert_eq!(tree.refresh_targets(), [root.clone()]);
        // A failed expanded directory is retried.
        tree.toggle(&src);
        tree.set_listing(&src, Err("x".into()));
        assert_eq!(tree.refresh_targets(), [root, src]);
    }

    #[test]
    fn listing_change_looks_at_names_and_kinds_only() {
        let root = Path::new("/r");
        let a = vec![entry(root, "a", false), entry(root, "b", true)];
        let mut same = a.clone();
        same[0].ignored = true;
        assert!(!listing_changed(&a, &same));
        assert!(listing_changed(&a, &a[..1]));
        let mut renamed = a.clone();
        renamed[0].name = "c".into();
        assert!(listing_changed(&a, &renamed));
        let mut kind = a.clone();
        kind[0].is_dir = true;
        assert!(listing_changed(&a, &kind));
        let mut link = a.clone();
        link[0].is_symlink = true;
        assert!(listing_changed(&a, &link));
    }

    #[test]
    fn result_change_covers_states_and_truncation() {
        let root = Path::new("/r");
        let entries = vec![entry(root, "a", false)];
        let state = DirState::Loaded { entries: entries.clone(), truncated: 0 };
        assert!(!result_changed(Some(&state), &Ok((entries.clone(), 0))));
        assert!(result_changed(Some(&state), &Ok((entries.clone(), 2))));
        assert!(result_changed(Some(&state), &Err("e".into())));
        assert!(result_changed(None, &Ok((entries.clone(), 0))));
        assert!(result_changed(Some(&DirState::Loading), &Ok((entries, 0))));
        assert!(!result_changed(Some(&DirState::Error("e".into())), &Err("e".into())));
        assert!(result_changed(Some(&DirState::Error("e".into())), &Err("f".into())));
    }

    #[test]
    fn relative_display_uses_os_separators() {
        let root = Path::new("/r");
        assert_eq!(relative_display(root, Path::new("/r")), ".");
        assert_eq!(relative_display(root, Path::new("/r/a.txt")), "a.txt");
        let nested = relative_display(root, &Path::new("/r").join("src").join("main.rs"));
        assert_eq!(nested, format!("src{}main.rs", std::path::MAIN_SEPARATOR));
        assert_eq!(relative_display(root, Path::new("/other/x")), Path::new("/other/x").display().to_string());
    }

    #[test]
    fn ignore_queries_are_repo_relative_with_slashes_and_dir_suffix() {
        let repo = Path::new("/repo");
        let root = repo.join("pkg");
        let dir = entry(&root, "target", true);
        let file = entry(&root, "x.log", false);
        assert_eq!(ignore_query(&dir, repo).as_deref(), Some("pkg/target/"));
        assert_eq!(ignore_query(&file, repo).as_deref(), Some("pkg/x.log"));
        assert_eq!(ignore_query(&entry(Path::new("/elsewhere"), "f", false), repo), None);
        let link = Entry { is_symlink: true, ..dir.clone() };
        assert_eq!(ignore_query(&link, repo).as_deref(), Some("pkg/target"), "a symlink is a file to Git");
        let entries = vec![dir, file, entry(Path::new("/elsewhere"), "f", false)];
        assert_eq!(ignore_queries(&entries, repo), ["pkg/target/", "pkg/x.log"]);
    }

    #[test]
    fn applying_ignored_marks_and_clears() {
        let repo = Path::new("/repo");
        let mut entries = vec![entry(repo, "target", true), entry(repo, "src", true), entry(repo, "a.log", false)];
        entries[1].ignored = true;
        let set: HashSet<String> = ["target/".to_owned(), "a.log".to_owned()].into_iter().collect();
        apply_ignored(&mut entries, repo, &set);
        assert_eq!(entries.iter().map(|e| e.ignored).collect::<Vec<_>>(), [true, false, true]);
        mark_all_ignored(&mut entries);
        assert!(entries.iter().all(|e| e.ignored));
    }

    #[test]
    fn children_inherit_ignored_from_the_directory_entry() {
        let root = PathBuf::from("/r");
        let mut tree = FileTree::new(root.clone());
        let mut target = entry(&root, "target", true);
        target.ignored = true;
        tree.set_listing(&root, loaded(vec![target, entry(&root, "src", true)]));
        assert!(tree.children_inherit_ignored(&root.join("target")));
        assert!(!tree.children_inherit_ignored(&root.join("src")));
        assert!(!tree.children_inherit_ignored(&root.join("missing")));
        assert!(!tree.children_inherit_ignored(&root), "the root is never inherited");
    }

    // ---- list_dir on a real directory ------------------------------------------------------

    #[test]
    fn list_dir_skips_git_but_shows_other_dotfiles_and_sorts() {
        let temp = tempfile::tempdir().unwrap();
        let p = temp.path();
        std::fs::create_dir(p.join(".git")).unwrap();
        std::fs::create_dir(p.join("Beta")).unwrap();
        std::fs::create_dir(p.join("alpha")).unwrap();
        std::fs::write(p.join(".gitignore"), "").unwrap();
        std::fs::write(p.join("b.txt"), "").unwrap();
        std::fs::write(p.join("A.txt"), "").unwrap();
        let (entries, cut) = list_dir(p, 100).unwrap();
        let got: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(got, ["alpha", "Beta", ".gitignore", "A.txt", "b.txt"]);
        assert_eq!(cut, 0);
        assert!(entries[0].is_dir && !entries[2].is_dir);
        assert_eq!(entries[0].path, p.join("alpha"));
        assert!(entries.iter().all(|e| !e.ignored && !e.is_symlink));
    }

    #[test]
    fn list_dir_skips_a_git_file_of_linked_worktrees() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join(".git"), "gitdir: /somewhere").unwrap();
        std::fs::write(temp.path().join("f"), "").unwrap();
        let (entries, _) = list_dir(temp.path(), 10).unwrap();
        assert_eq!(entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["f"]);
    }

    #[test]
    fn list_dir_truncates_after_sorting_and_counts_the_cut() {
        let temp = tempfile::tempdir().unwrap();
        for name in ["c", "a", "b", "d"] {
            std::fs::write(temp.path().join(name), "").unwrap();
        }
        std::fs::create_dir(temp.path().join("zdir")).unwrap();
        let (entries, cut) = list_dir(temp.path(), 3).unwrap();
        assert_eq!(entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["zdir", "a", "b"]);
        assert_eq!(cut, 2);
        let (all, none) = list_dir(temp.path(), 5).unwrap();
        assert_eq!((all.len(), none), (5, 0));
    }

    #[test]
    fn list_dir_reports_a_missing_directory() {
        let temp = tempfile::tempdir().unwrap();
        let err = list_dir(&temp.path().join("nope"), 10).unwrap_err();
        assert!(!err.is_empty());
        let file = temp.path().join("f");
        std::fs::write(&file, "").unwrap();
        assert!(list_dir(&file, 10).is_err());
    }

    #[test]
    fn list_dir_marks_symlinks_and_follows_them_for_the_kind() {
        let temp = tempfile::tempdir().unwrap();
        let p = temp.path();
        std::fs::create_dir(p.join("real")).unwrap();
        std::fs::write(p.join("file"), "").unwrap();
        let made = [
            make_symlink(&p.join("real"), &p.join("link_dir")),
            make_symlink(&p.join("file"), &p.join("link_file")),
            make_symlink(&p.join("missing"), &p.join("link_broken")),
        ];
        if made.iter().any(|ok| !ok) {
            return; // symlinks are not allowed here
        }
        let (entries, _) = list_dir(p, 100).unwrap();
        let by_name = |n: &str| entries.iter().find(|e| e.name == n).unwrap();
        assert!(by_name("link_dir").is_symlink && by_name("link_dir").is_dir);
        assert!(by_name("link_file").is_symlink && !by_name("link_file").is_dir);
        assert!(by_name("link_broken").is_symlink && !by_name("link_broken").is_dir, "a broken link is a file");
        assert!(!by_name("real").is_symlink && by_name("real").is_dir);
    }

    fn make_symlink(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        let result = std::os::unix::fs::symlink(target, link);
        #[cfg(windows)]
        let result = if target.is_dir() { std::os::windows::fs::symlink_dir(target, link) } else { std::os::windows::fs::symlink_file(target, link) };
        result.is_ok()
    }
}
