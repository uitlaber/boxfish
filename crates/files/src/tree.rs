//! The state of the file tree: what is loaded, expanded and selected, and the
//! flat list of rows it shows. No UI and no network.

use crate::paths::{file_name, is_within, parent};
use boxfish_core::ssh::{FileEntry, FileKind, SshError};
use boxfish_core::store::{FilesSort, SortBy};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

#[derive(Default)]
struct Dir {
    /// Kept while a reload runs, so the tree does not flash.
    entries: Option<Vec<Rc<FileEntry>>>,
    error: Option<SshError>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RowKind {
    Entry {
        entry: Rc<FileEntry>,
        open: bool,
    },
    /// Under an expanded folder that is still loading.
    Loading,
    /// Under an expanded folder with nothing to show.
    Empty,
    /// Under an expanded folder that could not be read.
    Error(SshError),
    /// The line where a new file or folder is being named.
    New {
        folder: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub depth: usize,
    /// The entry's path; for the other kinds, the folder they stand in.
    pub path: Rc<str>,
    pub kind: RowKind,
}

impl Row {
    pub fn entry(&self) -> Option<&Rc<FileEntry>> {
        match &self.kind {
            RowKind::Entry { entry, .. } => Some(entry),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Root {
    Loading,
    Empty,
    Failed,
    Shown,
}

pub(crate) fn arrange<T: std::borrow::Borrow<FileEntry>>(entries: &mut Vec<T>, sort: FilesSort) {
    let turned = |order: Ordering| match sort.descending {
        true => order.reverse(),
        false => order,
    };
    // The size of a link or a folder says nothing about what is in it.
    let size = |entry: &FileEntry| (entry.kind == FileKind::File).then_some(entry.size);
    let mut keyed: Vec<(String, T)> = entries
        .drain(..)
        .map(|entry| (entry.borrow().name.to_lowercase(), entry))
        .collect();
    keyed.sort_by(|(a_name, a), (b_name, b)| {
        let (a, b) = (a.borrow(), b.borrow());
        let by_name = || a_name.cmp(b_name).then_with(|| a.name.cmp(&b.name));
        b.opens_as_dir()
            .cmp(&a.opens_as_dir())
            .then_with(|| match sort.by {
                SortBy::Name => turned(by_name()),
                SortBy::Modified => turned(a.modified.cmp(&b.modified)).then_with(by_name),
                SortBy::Size => turned(size(a).cmp(&size(b))).then_with(by_name),
            })
    });
    entries.extend(keyed.into_iter().map(|(_, entry)| entry));
}

#[derive(Default)]
pub struct Tree {
    root: String,
    dirs: HashMap<String, Dir>,
    expanded: HashSet<String>,
    show_hidden: bool,
    sort: FilesSort,
    rows: Vec<Row>,
    /// Row index by entry path.
    index: HashMap<Rc<str>, usize>,
    selected: HashSet<Rc<str>>,
    cursor: Option<Rc<str>>,
    anchor: Option<Rc<str>>,
    /// A pending new item: the folder and whether it is a folder.
    new_item: Option<(String, bool)>,
}

impl Tree {
    pub fn root(&self) -> &str {
        &self.root
    }

    /// Shows another folder. Everything loaded is forgotten.
    pub fn set_root(&mut self, root: impl Into<String>) {
        *self = Self {
            root: root.into(),
            show_hidden: self.show_hidden,
            sort: self.sort,
            ..Self::default()
        };
        self.rebuild();
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn root_state(&self) -> Root {
        match self.dirs.get(&self.root) {
            Some(Dir { error: Some(_), .. }) => Root::Failed,
            Some(Dir {
                entries: Some(_), ..
            }) if self.rows.is_empty() => Root::Empty,
            Some(Dir {
                entries: Some(_), ..
            }) => Root::Shown,
            _ => Root::Loading,
        }
    }

    pub fn error(&self, dir: &str) -> Option<&SshError> {
        self.dirs.get(dir)?.error.as_ref()
    }

    pub fn show_hidden(&self) -> bool {
        self.show_hidden
    }

    pub fn set_show_hidden(&mut self, show: bool) {
        self.show_hidden = show;
        self.rebuild();
    }

    pub fn sort(&self) -> FilesSort {
        self.sort
    }

    pub fn set_sort(&mut self, sort: FilesSort) {
        self.sort = sort;
        for entries in self.dirs.values_mut().filter_map(|d| d.entries.as_mut()) {
            arrange(entries, sort);
        }
        self.rebuild();
    }

    /// The listed entries of a loaded folder, hidden ones included.
    pub fn entries(&self, dir: &str) -> Option<&[Rc<FileEntry>]> {
        self.dirs.get(dir)?.entries.as_deref()
    }

    /// The root and every expanded folder: what a refresh reloads.
    pub fn open_dirs(&self) -> Vec<String> {
        let mut dirs: Vec<String> = self.expanded.iter().cloned().collect();
        dirs.push(self.root.clone());
        dirs.sort();
        dirs
    }

    pub fn needs_load(&self, dir: &str) -> bool {
        self.dirs
            .get(dir)
            .is_none_or(|d| d.entries.is_none() && d.error.is_none())
    }

    pub fn loaded(&mut self, dir: &str, result: Result<Vec<FileEntry>, SshError>) {
        self.loaded_in_order(dir, result, None);
    }

    pub fn loaded_in_order(
        &mut self,
        dir: &str,
        result: Result<Vec<FileEntry>, SshError>,
        order: Option<FilesSort>,
    ) {
        let state = self.dirs.entry(dir.to_string()).or_default();
        match result {
            Ok(entries) => {
                state.error = None;
                // A server could send names that are paths; they are not shown.
                let usable = |e: &FileEntry| {
                    !matches!(e.name.as_str(), "" | "." | "..") && !e.name.contains('/')
                };
                let mut entries: Vec<_> = entries.into_iter().filter(usable).map(Rc::new).collect();
                if order != Some(self.sort) {
                    arrange(&mut entries, self.sort);
                }
                state.entries = Some(entries);
            }
            Err(error) => {
                state.entries = None;
                state.error = Some(error);
            }
        }
        self.rebuild();
    }

    pub fn is_open(&self, dir: &str) -> bool {
        self.expanded.contains(dir)
    }

    /// Opens a folder. `true` means its listing has to be fetched.
    pub fn expand(&mut self, dir: &str) -> bool {
        self.expanded.insert(dir.to_string());
        // A folder that failed before is tried again.
        if self.dirs.get(dir).is_some_and(|d| d.error.is_some()) {
            self.dirs.remove(dir);
        }
        self.rebuild();
        self.needs_load(dir)
    }

    pub fn collapse(&mut self, dir: &str) {
        self.expanded.remove(dir);
        self.rebuild();
    }

    pub fn collapse_all(&mut self) {
        self.expanded.clear();
        self.rebuild();
    }

    pub fn begin_new(&mut self, dir: &str, folder: bool) {
        self.new_item = Some((dir.to_string(), folder));
        self.rebuild();
    }

    pub fn end_new(&mut self) {
        self.new_item = None;
        self.rebuild();
    }

    pub fn new_row(&self) -> Option<usize> {
        self.rows
            .iter()
            .position(|r| matches!(r.kind, RowKind::New { .. }))
    }

    /// Forgets a removed item and everything under it.
    pub fn removed(&mut self, path: &str) {
        let dir = parent(path).to_string();
        if let Some(entries) = self.dirs.get_mut(&dir).and_then(|d| d.entries.as_mut()) {
            entries.retain(|e| e.path != path);
        }
        self.dirs.retain(|d, _| !is_within(d, path));
        self.expanded.retain(|d| !is_within(d, path));
        self.rebuild();
    }

    /// Moves what was known about `from` to `to`, so a renamed folder stays open.
    pub fn renamed(&mut self, from: &str, to: &str) {
        let moved = |p: &str| is_within(p, from).then(|| format!("{to}{}", &p[from.len()..]));
        self.expanded = std::mem::take(&mut self.expanded)
            .into_iter()
            .map(|d| moved(&d).unwrap_or(d))
            .collect();
        self.dirs = std::mem::take(&mut self.dirs)
            .into_iter()
            .map(|(d, mut state)| match moved(&d) {
                Some(new) => {
                    for entry in state.entries.iter_mut().flatten() {
                        if let Some(path) = moved(&entry.path) {
                            Rc::make_mut(entry).path = path;
                        }
                    }
                    (new, state)
                }
                None => (d, state),
            })
            .collect();
        if let Some(entries) = self
            .dirs
            .get_mut(parent(from))
            .and_then(|d| d.entries.as_mut())
        {
            for entry in entries.iter_mut().filter(|e| e.path == from) {
                let entry = Rc::make_mut(entry);
                entry.path = to.to_string();
                entry.name = file_name(to).to_string();
            }
            arrange(entries, self.sort);
        }
        self.rebuild();
        self.select_only(to);
    }

    fn rebuild(&mut self) {
        let mut rows = Vec::new();
        let root = self.root.clone();
        self.push_dir(&root, 0, &mut rows);
        self.rows = rows;
        self.index = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.entry().is_some())
            .map(|(at, row)| (row.path.clone(), at))
            .collect();
        // Nothing invisible stays selected: a delete must never touch what the
        // person cannot see.
        let index = &self.index;
        self.selected.retain(|p| index.contains_key(p));
        if let Some(cursor) = self.cursor.clone()
            && !index.contains_key(&cursor)
        {
            let mut up: &str = &cursor;
            self.cursor = None;
            while up != "/" && up != self.root {
                up = parent(up);
                if let Some((path, _)) = index.get_key_value(up) {
                    self.cursor = Some(path.clone());
                    break;
                }
            }
            if self.selected.is_empty() {
                self.selected.extend(self.cursor.clone());
            }
        }
        if self.anchor.as_ref().is_some_and(|a| !index.contains_key(a)) {
            self.anchor = self.cursor.clone();
        }
    }

    fn push_dir(&self, dir: &str, depth: usize, rows: &mut Vec<Row>) {
        let new_here = self.new_item.as_ref().filter(|(d, _)| d == dir);
        let note = |kind| Row {
            depth,
            path: dir.into(),
            kind,
        };
        if let Some((_, folder)) = new_here {
            rows.push(note(RowKind::New { folder: *folder }));
        }
        let state = self.dirs.get(dir);
        // The root's own states are drawn over the whole panel, not as rows.
        let nested = depth > 0;
        if let Some(error) = state.and_then(|s| s.error.as_ref()) {
            if nested {
                rows.push(note(RowKind::Error(error.clone())));
            }
            return;
        }
        let Some(entries) = state.and_then(|s| s.entries.as_ref()) else {
            if nested {
                rows.push(note(RowKind::Loading));
            }
            return;
        };
        let before = rows.len();
        for entry in entries {
            if !self.show_hidden && entry.name.starts_with('.') {
                continue;
            }
            let open = entry.opens_as_dir() && self.expanded.contains(&entry.path);
            rows.push(Row {
                depth,
                path: entry.path.as_str().into(),
                kind: RowKind::Entry {
                    entry: entry.clone(),
                    open,
                },
            });
            if open {
                self.push_dir(&entry.path, depth + 1, rows);
            }
        }
        if nested && rows.len() == before && new_here.is_none() {
            rows.push(note(RowKind::Empty));
        }
    }

    pub fn row_of(&self, path: &str) -> Option<usize> {
        self.index.get(path).copied()
    }

    pub fn entry(&self, path: &str) -> Option<&Rc<FileEntry>> {
        self.rows.get(self.row_of(path)?)?.entry()
    }

    pub fn is_selected(&self, path: &str) -> bool {
        self.selected.contains(path)
    }

    pub fn cursor(&self) -> Option<&Rc<FileEntry>> {
        self.entry(self.cursor.as_deref()?)
    }

    pub fn cursor_row(&self) -> Option<usize> {
        self.row_of(self.cursor.as_deref()?)
    }

    /// Selected entries in the order they are shown.
    pub fn selected(&self) -> Vec<Rc<FileEntry>> {
        let mut rows: Vec<usize> = self
            .selected
            .iter()
            .filter_map(|p| self.row_of(p))
            .collect();
        rows.sort_unstable();
        rows.into_iter()
            .filter_map(|at| self.rows[at].entry().cloned())
            .collect()
    }

    /// Selected entries without those inside another selected folder, so
    /// nothing is handled twice.
    pub fn selected_roots(&self) -> Vec<Rc<FileEntry>> {
        let mut out: Vec<Rc<FileEntry>> = Vec::new();
        for entry in self.selected() {
            // Rows come parents first, so an enclosing folder is already here.
            if !out
                .iter()
                .any(|o| o.opens_as_dir() && is_within(&entry.path, &o.path))
            {
                out.push(entry);
            }
        }
        out
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.cursor = None;
        self.anchor = None;
    }

    pub fn select_only(&mut self, path: &str) {
        let Some((path, _)) = self.index.get_key_value(path) else {
            return;
        };
        let path = path.clone();
        self.selected = HashSet::from([path.clone()]);
        self.cursor = Some(path.clone());
        self.anchor = Some(path);
    }

    /// Ctrl+click.
    pub fn toggle(&mut self, path: &str) {
        let Some((path, _)) = self.index.get_key_value(path) else {
            return;
        };
        let path = path.clone();
        if !self.selected.remove(&path) {
            self.selected.insert(path.clone());
        }
        self.cursor = Some(path.clone());
        self.anchor = Some(path);
    }

    /// Shift+click: everything from the anchor to `path`.
    pub fn select_to(&mut self, path: &str) {
        let Some((path, &to)) = self.index.get_key_value(path) else {
            return;
        };
        let path = path.clone();
        let from = self
            .anchor
            .as_deref()
            .and_then(|a| self.row_of(a))
            .unwrap_or(to);
        self.selected = self.rows[from.min(to)..=from.max(to)]
            .iter()
            .filter(|row| row.entry().is_some())
            .map(|row| row.path.clone())
            .collect();
        self.cursor = Some(path);
        if self.anchor.is_none() {
            self.anchor = self.cursor.clone();
        }
    }

    pub fn select_all(&mut self) {
        self.selected = self.index.keys().cloned().collect();
    }

    /// Moves the cursor over entry rows; with `extend`, the selection follows.
    pub fn step(&mut self, delta: isize, extend: bool) {
        let entries: Vec<usize> = (0..self.rows.len())
            .filter(|at| self.rows[*at].entry().is_some())
            .collect();
        if entries.is_empty() {
            return;
        }
        let at = match self.cursor_row() {
            Some(row) => {
                let at = entries.partition_point(|e| *e < row);
                (at as isize).saturating_add(delta)
            }
            None if delta < 0 => entries.len() as isize - 1,
            None => 0,
        };
        let at = at.clamp(0, entries.len() as isize - 1) as usize;
        let path = self.rows[entries[at]].path.clone();
        match extend {
            true => self.select_to(&path),
            false => self.select_only(&path),
        }
    }

    /// The right arrow. Returns a folder that now has to be loaded.
    pub fn right(&mut self) -> Option<String> {
        let entry = self.cursor()?.clone();
        if !entry.opens_as_dir() {
            return None;
        }
        if !self.expanded.contains(&entry.path) {
            return self.expand(&entry.path).then(|| entry.path.clone());
        }
        let next = self.cursor_row()? + 1;
        if let Some(row) = self.rows.get(next)
            && row.entry().is_some_and(|e| parent(&e.path) == entry.path)
        {
            let path = row.path.clone();
            self.select_only(&path);
        }
        None
    }

    /// The left arrow: close the folder, or go to the parent.
    pub fn left(&mut self) {
        let Some(entry) = self.cursor().cloned() else {
            return;
        };
        if entry.opens_as_dir() && self.expanded.contains(&entry.path) {
            self.collapse(&entry.path);
        } else {
            let up = parent(&entry.path).to_string();
            self.select_only(&up);
        }
    }

    /// Type-ahead: selects the next name starting with `prefix`.
    pub fn find(&mut self, prefix: &str) -> bool {
        let prefix = prefix.to_lowercase();
        let count = self.rows.len();
        let current = self.cursor_row().unwrap_or(0);
        // A single letter moves on; a longer prefix may stay where it is.
        let skip = usize::from(prefix.chars().count() == 1 && self.cursor.is_some());
        let found = (0..count)
            .map(|step| (current + skip + step) % count)
            .find(|at| {
                self.rows[*at]
                    .entry()
                    .is_some_and(|e| e.name.to_lowercase().starts_with(&prefix))
            });
        match found {
            Some(at) => {
                let path = self.rows[at].path.clone();
                self.select_only(&path);
                true
            }
            None => false,
        }
    }

    /// Where an upload or a new item goes when aimed at the cursor.
    pub fn target_dir(&self) -> String {
        match self.cursor() {
            Some(entry) if entry.opens_as_dir() => entry.path.clone(),
            Some(entry) => parent(&entry.path).to_string(),
            None => self.root.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use boxfish_core::ssh::FileKind;

    fn entry(path: &str, dir: bool) -> FileEntry {
        FileEntry {
            name: file_name(path).into(),
            path: path.into(),
            kind: if dir { FileKind::Dir } else { FileKind::File },
            size: 1,
            modified: None,
            permissions: None,
            target_is_dir: false,
        }
    }

    fn tree() -> Tree {
        let mut tree = Tree::default();
        tree.set_root("/r");
        tree.loaded(
            "/r",
            Ok(vec![
                entry("/r/.git", true),
                entry("/r/a", true),
                entry("/r/b", true),
                entry("/r/x.txt", false),
                entry("/r/y.txt", false),
            ]),
        );
        tree
    }

    #[test]
    fn sorts_inside_each_folder_with_folders_first() {
        let made = |path: &str, dir, size, modified| FileEntry {
            size,
            modified: Some(modified),
            ..entry(path, dir)
        };
        let mut tree = Tree::default();
        tree.set_root("/r");
        tree.loaded(
            "/r",
            Ok(vec![
                made("/r/b.log", false, 5, 30),
                made("/r/A.log", false, 9, 10),
                made("/r/old", true, 4096, 1),
                made("/r/c.log", false, 5, 20),
                made("/r/new", true, 1, 2),
            ]),
        );
        tree.expand("/r/new");
        let inside = vec![made("/r/new/1", false, 1, 7), made("/r/new/2", false, 2, 8)];
        tree.loaded("/r/new", Ok(inside));
        tree.select_only("/r/c.log");
        let mut order = |by, descending| {
            tree.set_sort(FilesSort { by, descending });
            names(&tree).join(" ").replace("   ", " ")
        };
        assert_eq!(order(SortBy::Name, false), "new 1 2 old A.log b.log c.log");
        assert_eq!(order(SortBy::Name, true), "old new 2 1 c.log b.log A.log");
        assert_eq!(
            order(SortBy::Modified, true),
            "new 2 1 old b.log c.log A.log"
        );
        // Equal sizes stay in the order of names, folders have none.
        assert_eq!(order(SortBy::Size, true), "new 2 1 old A.log b.log c.log");
        assert_eq!(order(SortBy::Size, false), "new 1 2 old b.log c.log A.log");
        assert!(tree.is_selected("/r/c.log"));
        tree.set_root("/r/new");
        assert_eq!(tree.sort().by, SortBy::Size);
    }

    fn names(tree: &Tree) -> Vec<String> {
        tree.rows()
            .iter()
            .map(|r| match &r.kind {
                RowKind::Entry { entry, .. } => format!("{}{}", "  ".repeat(r.depth), entry.name),
                other => format!("{}{other:?}", "  ".repeat(r.depth)),
            })
            .collect()
    }

    fn selected(tree: &Tree) -> Vec<String> {
        tree.selected().iter().map(|e| e.path.clone()).collect()
    }

    #[test]
    fn expands_loads_and_hides() {
        let mut t = tree();
        assert_eq!(names(&t), ["a", "b", "x.txt", "y.txt"]);
        assert_eq!(t.root_state(), Root::Shown);
        assert!(t.expand("/r/a"));
        assert_eq!(names(&t)[1], "  Loading");
        t.loaded("/r/a", Ok(vec![]));
        assert_eq!(names(&t)[1], "  Empty");
        t.loaded("/r/a", Err(SshError::PermissionDenied("/r/a".into())));
        assert!(names(&t)[1].starts_with("  Error"));
        t.collapse("/r/a");
        // Opening again retries.
        assert!(t.expand("/r/a"));
        t.loaded("/r/a", Ok(vec![entry("/r/a/c", false)]));
        assert_eq!(names(&t)[..3], ["a", "  c", "b"]);
        t.set_show_hidden(true);
        assert_eq!(names(&t)[0], ".git");
        t.collapse_all();
        assert_eq!(t.rows().len(), 5);
        t.loaded("/r", Ok(vec![]));
        assert_eq!(t.root_state(), Root::Empty);
    }

    #[test]
    fn selection_ranges_and_hidden_rows() {
        let mut t = tree();
        t.select_only("/r/b");
        t.select_to("/r/y.txt");
        assert_eq!(selected(&t), ["/r/b", "/r/x.txt", "/r/y.txt"]);
        t.toggle("/r/x.txt");
        t.toggle("/r/a");
        assert_eq!(selected(&t), ["/r/a", "/r/b", "/r/y.txt"]);
        t.expand("/r/a");
        t.loaded("/r/a", Ok(vec![entry("/r/a/c", false)]));
        t.select_only("/r/a");
        t.toggle("/r/a/c");
        assert_eq!(selected(&t), ["/r/a", "/r/a/c"]);
        assert_eq!(t.selected_roots().len(), 1);
        // Collapsing drops the invisible selection and moves the cursor up.
        t.collapse("/r/a");
        assert_eq!(selected(&t), ["/r/a"]);
        assert_eq!(t.cursor().unwrap().path, "/r/a");
    }

    #[test]
    fn keyboard_moves() {
        let mut t = tree();
        t.step(1, false);
        assert_eq!(selected(&t), ["/r/a"]);
        t.step(2, true);
        assert_eq!(selected(&t), ["/r/a", "/r/b", "/r/x.txt"]);
        t.step(100, false);
        assert_eq!(selected(&t), ["/r/y.txt"]);
        t.step(-100, false);
        assert_eq!(t.right(), Some("/r/a".into()));
        t.loaded("/r/a", Ok(vec![entry("/r/a/c", false)]));
        assert_eq!(t.right(), None);
        assert_eq!(selected(&t), ["/r/a/c"]);
        assert_eq!(t.target_dir(), "/r/a");
        t.left();
        assert_eq!(selected(&t), ["/r/a"]);
        t.left();
        assert!(!t.is_open("/r/a"));
        assert!(t.find("y"));
        assert_eq!(selected(&t), ["/r/y.txt"]);
        assert!(t.find("x.t"));
        assert_eq!(selected(&t), ["/r/x.txt"]);
        assert!(!t.find("zz"));
    }

    #[test]
    fn rename_and_remove_keep_folders_open() {
        let mut t = tree();
        t.expand("/r/a");
        t.loaded("/r/a", Ok(vec![entry("/r/a/c", false)]));
        t.renamed("/r/a", "/r/z");
        assert_eq!(names(&t)[..3], ["b", "z", "  c"]);
        assert_eq!(selected(&t), ["/r/z"]);
        assert!(t.entry("/r/z/c").is_some());
        t.removed("/r/z");
        assert_eq!(names(&t), ["b", "x.txt", "y.txt"]);
        assert!(selected(&t).is_empty());
    }

    #[test]
    fn new_item_row_and_bad_names_from_the_server() {
        let mut t = tree();
        t.expand("/r/b");
        t.loaded("/r/b", Ok(vec![]));
        t.begin_new("/r/b", false);
        assert_eq!(t.new_row(), Some(2));
        assert_eq!(names(&t)[2], "  New { folder: false }");
        t.end_new();
        assert_eq!(names(&t)[2], "  Empty");
        let mut evil = entry("/r/b/x", false);
        evil.name = "../x".into();
        t.loaded("/r/b", Ok(vec![evil]));
        assert_eq!(names(&t)[2], "  Empty");
    }
}
