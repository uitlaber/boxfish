//! The file tree of one server.

mod code;
mod drives;
mod favorites;
mod jobs;
mod local;
mod mutations;
mod rights;
mod trash;
mod versions;
mod view;

use crate::dialogs::{Choice, Look, Question};
use crate::external::{self, ExternalEditor, Launcher};
use crate::paths::{self, file_name, join, parent};
use crate::transfers::{Job, TransferInfo, TransferKind, TransferState};
use crate::tree::{Root, RowKind, Tree};
use boxfish_core::ssh::{FileEntry, FileKind, Sftp, SshError};
use boxfish_core::store::{FilesSort, SortBy};
use boxfish_core::versions::Versions;
use gpui_kit::{
    component::{
        ActiveTheme as _,
        input::{InputEvent, InputState},
    },
    *,
};
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

pub(crate) const CONTEXT: &str = "BoxfishFiles";

/// The widths the panel is designed for.
pub const MIN_WIDTH: f32 = 240.;
pub const MAX_WIDTH: f32 = 600.;
/// Folders the panel can go back through.
const VISITED: usize = 50;

actions!(
    boxfish_files,
    [
        /// Opens the file, or opens and closes the folder.
        Open,
        /// Opens a copy in the external editor; the changes are sent by a button.
        OpenInEditor,
        /// Asks for another external editor.
        ChooseEditor,
        /// Shows the end of the file and what is added to it.
        FollowLog,
        /// Shows what the file held before it was changed.
        ShowVersions,
        TransferSelection,
        Reveal,
        SwitchSide,
        ShowDrives,
        Download,
        UploadHere,
        NewFile,
        NewFolder,
        OpenInTerminal,
        CopyPath,
        /// Marks the folder under the cursor as a favorite.
        AddFavorite,
        RemoveFavorite,
        Rename,
        /// Asks who may read, write and run the file.
        Permissions,
        Delete,
        Refresh,
        SelectUp,
        SelectDown,
        ExtendUp,
        ExtendDown,
        SelectFirst,
        SelectLast,
        PageUp,
        PageDown,
        SelectAll,
        CollapseOrParent,
        ExpandOrChild,
        GoUp,
        GoBack,
        GoHome,
        EnterFolder,
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    let context = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", SelectUp, context),
        KeyBinding::new("down", SelectDown, context),
        KeyBinding::new("shift-up", ExtendUp, context),
        KeyBinding::new("shift-down", ExtendDown, context),
        KeyBinding::new("home", SelectFirst, context),
        KeyBinding::new("end", SelectLast, context),
        KeyBinding::new("pageup", PageUp, context),
        KeyBinding::new("pagedown", PageDown, context),
        KeyBinding::new("left", CollapseOrParent, context),
        KeyBinding::new("right", ExpandOrChild, context),
        KeyBinding::new("alt-up", GoUp, context),
        KeyBinding::new("alt-left", GoBack, context),
        KeyBinding::new("alt-d", ShowDrives, context),
        KeyBinding::new("alt-home", GoHome, context),
        KeyBinding::new("enter", Open, context),
        KeyBinding::new("f2", Rename, context),
        KeyBinding::new("delete", Delete, context),
        KeyBinding::new("f6", TransferSelection, context),
        KeyBinding::new("tab", SwitchSide, context),
        KeyBinding::new("f5", Refresh, context),
        KeyBinding::new(primary!("a"), SelectAll, context),
        KeyBinding::new(primary!("c"), CopyPath, context),
    ]);
    // Keyboards of a Mac often have no key that deletes forward.
    if cfg!(target_os = "macos") {
        cx.bind_keys([KeyBinding::new("cmd-backspace", Delete, context)]);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilesEvent {
    ShowComputer,
    /// The person wants to read or edit this file.
    Open {
        path: String,
    },
    /// The person wants to watch what is added to this file.
    Follow {
        path: String,
    },
    /// Show a shell in this folder; see [`crate::cd_command`].
    OpenInTerminal {
        directory: String,
    },
    /// The person wants to choose the external editor; answer with
    /// [`FilesPanel::set_external_editor`].
    ChooseEditor,
    /// The file was written: sent from an external editor or restored.
    Written {
        path: String,
    },
    /// The person chose another order; keep it for the next time.
    Sorted(FilesSort),
    /// The person marked a folder or took the mark off; keep the list and
    /// answer with [`FilesPanel::set_favorites`].
    Favorite {
        path: String,
        on: bool,
    },
    /// The connection is gone and the person asked for a new one; answer
    /// with [`FilesPanel::set_sftp`].
    Reconnect,
}

enum Naming {
    Rename { path: String },
    New { dir: String, folder: bool },
}

struct Edit {
    naming: Naming,
    input: Entity<InputState>,
    _subscription: Subscription,
}

struct PathEdit {
    input: Entity<InputState>,
    _subscription: Subscription,
}

pub struct FilesPanel {
    local: bool,
    drive_menu: Option<(Entity<component::menu::PopupMenu>, Subscription)>,
    /// `None` when there is nowhere to keep them.
    favorites: Option<Vec<String>>,
    favorites_list: Option<favorites::Favorites>,
    /// Where the press that closed the list was.
    favorites_closed_by: Option<Point<Pixels>>,
    #[cfg(test)]
    pub(crate) test_trash: Option<std::path::PathBuf>,
    #[cfg(test)]
    pub(crate) test_drives: Option<Vec<(String, String)>>,
    peer: Option<WeakEntity<Self>>,
    sftp: Sftp,
    server: SharedString,
    production: bool,
    home: String,
    /// Folders shown before this one, the latest last.
    visited: Vec<String>,
    tree: Tree,
    /// Listings being fetched. Dropping one cancels it.
    loads: HashMap<String, Task<()>>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    path_edit: Option<PathEdit>,
    edit: Option<Edit>,
    jobs: Vec<Job>,
    next_job: u64,
    disconnected: Option<SharedString>,
    typed: String,
    typed_reset: Option<Task<()>>,
    /// A right press landed on a row, not on the empty space below.
    pressed_row: bool,
    codes: Vec<code::Session>,
    external: Option<ExternalEditor>,
    launcher: Launcher,
    versions: Option<Versions>,
    start: Option<Task<()>>,
    /// The rights being asked from the server.
    rights: Option<Task<()>>,
    /// There is room for the date beside the size.
    wide: bool,
    width: f32,
}

impl EventEmitter<FilesEvent> for FilesPanel {}

impl Focusable for FilesPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl FilesPanel {
    pub fn new(
        sftp: Sftp,
        server: impl Into<SharedString>,
        production: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::empty(sftp, server.into(), production, cx);
        this.find_home(cx);
        this
    }

    fn empty(sftp: Sftp, server: SharedString, production: bool, cx: &mut Context<Self>) -> Self {
        Self {
            local: false,
            drive_menu: None,
            favorites: Some(Vec::new()),
            favorites_list: None,
            favorites_closed_by: None,
            #[cfg(test)]
            test_trash: None,
            #[cfg(test)]
            test_drives: None,
            peer: None,
            sftp,
            server,
            production,
            home: "/".into(),
            visited: Vec::new(),
            tree: Tree::default(),
            loads: HashMap::new(),
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            path_edit: None,
            edit: None,
            jobs: Vec::new(),
            next_job: 0,
            disconnected: None,
            typed: String::new(),
            typed_reset: None,
            pressed_row: false,
            codes: Vec::new(),
            external: None,
            launcher: external::default_launcher(),
            versions: None,
            start: None,
            rights: None,
            wide: false,
            width: 0.,
        }
    }

    fn find_home(&mut self, cx: &mut Context<Self>) {
        let home = self.sftp.home();
        self.start = Some(cx.spawn(async move |this, cx| {
            let home = home.await;
            let _ = this.update(cx, |this, cx| match home {
                Ok(home) => {
                    this.home = home.clone();
                    // The application may already have chosen a folder.
                    if this.tree.root().is_empty() {
                        this.set_root(home, cx);
                    }
                }
                Err(error) => {
                    this.note_lost(&error);
                    this.tree.set_root("/");
                    this.tree.loaded("/", Err(error));
                    cx.notify();
                }
            });
        }));
    }

    /// Shows a listing no server sent, for tests of very large folders.
    #[cfg(test)]
    pub(crate) fn show_listing(&mut self, entries: Vec<FileEntry>, cx: &mut Context<Self>) {
        let root = self.tree.root().to_string();
        self.tree.loaded(&root, Ok(entries));
        cx.notify();
    }

    /// What "Download" does once a folder is picked, without the system dialog.
    #[cfg(test)]
    pub(crate) fn save_selection_into(
        &mut self,
        folder: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = self.tree.selected_roots();
        self.download_selection(
            items,
            local::resolve(&folder.to_string_lossy(), "/", "/"),
            window,
            cx,
        );
    }

    /// The host was renamed or moved to another environment.
    pub fn set_server(
        &mut self,
        server: impl Into<SharedString>,
        production: bool,
        cx: &mut Context<Self>,
    ) {
        self.server = server.into();
        self.production = production;
        cx.notify();
    }

    pub fn server(&self) -> &SharedString {
        &self.server
    }

    /// The folder shown at the top; empty until the server has answered.
    pub fn root(&self) -> &str {
        self.tree.root()
    }

    pub fn selected_paths(&self) -> Vec<String> {
        self.tree
            .selected()
            .iter()
            .map(|e| e.path.clone())
            .collect()
    }

    /// Names of the rows on screen or scrolled out of it, top to bottom.
    pub fn visible_names(&self) -> Vec<String> {
        let entries = self.tree.rows().iter().filter_map(|r| r.entry());
        entries.map(|e| e.name.clone()).collect()
    }

    pub fn transfers(&self) -> Vec<TransferInfo> {
        self.jobs.iter().map(|job| job.info.clone()).collect()
    }

    pub fn is_disconnected(&self) -> bool {
        self.disconnected.is_some()
    }

    /// The program "Open in" starts. Files already open stay where they are.
    pub fn set_external_editor(&mut self, editor: Option<ExternalEditor>, cx: &mut Context<Self>) {
        self.external = editor;
        cx.notify();
    }

    /// The order of the files.
    pub fn set_sort(&mut self, sort: FilesSort, cx: &mut Context<Self>) {
        if self.tree.sort() != sort {
            self.tree.set_sort(sort);
            cx.notify();
        }
    }

    /// A click on the name of a column: sorts by it, and again turns the order.
    fn sort_by(&mut self, by: SortBy, cx: &mut Context<Self>) {
        let now = self.tree.sort();
        let sort = FilesSort {
            by,
            // New and big files are what is looked for.
            descending: match now.by == by {
                true => !now.descending,
                false => by != SortBy::Name,
            },
        };
        self.tree.set_sort(sort);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.emit(FilesEvent::Sorted(sort));
        cx.notify();
    }

    /// Where the old contents of changed files are kept.
    pub fn set_versions(&mut self, versions: Option<Versions>) {
        self.versions = versions;
    }

    /// Replaces how the external editor is started.
    pub fn set_launcher(&mut self, launcher: Launcher) {
        self.launcher = launcher;
    }

    /// Tells the panel the connection is gone.
    pub fn set_disconnected(&mut self, reason: Option<SharedString>, cx: &mut Context<Self>) {
        self.disconnected = reason;
        cx.notify();
    }

    /// Continues on a new connection, keeping what is expanded.
    pub fn set_sftp(&mut self, sftp: Sftp, cx: &mut Context<Self>) {
        self.sftp = sftp;
        self.disconnected = None;
        self.loads.clear();
        match self.tree.root().is_empty() {
            true => self.find_home(cx),
            false => self.refresh(cx),
        }
        cx.notify();
    }

    pub fn set_root(&mut self, root: String, cx: &mut Context<Self>) {
        self.loads.clear();
        self.edit = None;
        self.tree.set_root(root.clone());
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.load(root, cx);
        cx.notify();
    }

    fn load(&mut self, dir: String, cx: &mut Context<Self>) {
        self.load_selecting(dir, None, cx);
    }

    fn load_selecting(&mut self, dir: String, select: Option<String>, cx: &mut Context<Self>) {
        let order = self.local.then(|| self.tree.sort());
        let hidden = self.tree.show_hidden();
        let path = dir.clone();
        let sftp = self.sftp.clone();
        let listing = cx.background_spawn(async move {
            if let Some(sort) = order {
                let mut entries = local::list(&path, hidden)?;
                crate::tree::arrange(&mut entries, sort);
                Ok(entries)
            } else {
                sftp.list(path).await
            }
        });
        let key = dir.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = listing.await;
            let _ = this.update(cx, |this, cx| {
                this.loads.remove(&dir);
                if let Err(error) = &result {
                    this.note_lost(error);
                }
                // A refresh that found the connection gone keeps the tree.
                let lost = matches!(result, Err(SshError::Disconnected(_)));
                if !(lost && this.tree.entries(&dir).is_some()) {
                    this.tree.loaded_in_order(&dir, result, order);
                    if let Some(path) = select {
                        this.tree.select_only(&path);
                        this.reveal_cursor(cx);
                    }
                }
                cx.notify();
            });
        });
        self.loads.insert(key, task);
    }

    fn note_lost(&mut self, error: &SshError) {
        if let SshError::Disconnected(reason) = error {
            self.disconnected = Some(reason.clone().into());
        }
    }

    /// Reads the root and every expanded folder again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.tree.root().is_empty() {
            return self.find_home(cx);
        }
        for dir in self.tree.open_dirs() {
            self.load(dir, cx);
        }
    }

    /// Reloads `dir` if it is part of what the tree shows.
    fn reload(&mut self, dir: &str, cx: &mut Context<Self>) {
        if dir == self.tree.root() || self.tree.entries(dir).is_some() {
            self.load(dir.to_string(), cx);
        }
    }

    fn toggle(&mut self, dir: &str, cx: &mut Context<Self>) {
        if self.tree.is_open(dir) {
            self.tree.collapse(dir);
        } else {
            // Loaded again even when cached: the cache shows while it runs.
            self.tree.expand(dir);
            self.load(dir.to_string(), cx);
        }
        cx.notify();
    }

    fn reveal_cursor(&mut self, cx: &mut Context<Self>) {
        if let Some(at) = self.tree.cursor_row() {
            self.scroll.scroll_to_item(at, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn step(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        self.tree.step(delta, extend);
        self.reveal_cursor(cx);
    }

    /// How many rows fit on a page.
    fn page(&self) -> isize {
        let height = self.scroll.0.borrow().base_handle.bounds().size.height;
        ((f32::from(height) / view::ROW) as isize - 1).max(1)
    }

    fn click(
        &mut self,
        path: &str,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        let modifiers = event.modifiers();
        if modifiers.secondary(cx) {
            self.tree.toggle(path);
        } else if modifiers.shift {
            self.tree.select_to(path);
        } else {
            self.tree.select_only(path);
            let Some(entry) = self.tree.entry(path).cloned() else {
                return;
            };
            if entry.opens_as_dir() {
                self.toggle(path, cx);
            } else if !self.local && event.click_count() == 2 {
                cx.emit(FilesEvent::Open {
                    path: entry.path.clone(),
                });
            }
        }
        cx.notify();
    }

    fn open_cursor(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.tree.cursor().cloned() else {
            return;
        };
        if entry.opens_as_dir() {
            self.toggle(&entry.path, cx);
        } else if !self.local {
            cx.emit(FilesEvent::Open {
                path: entry.path.clone(),
            });
        }
    }

    fn follow_cursor(&mut self, cx: &mut Context<Self>) {
        if let Some(entry) = self.tree.cursor().filter(|entry| !entry.opens_as_dir()) {
            cx.emit(FilesEvent::Follow {
                path: entry.path.clone(),
            });
        }
    }

    fn go_up(&mut self, cx: &mut Context<Self>) {
        let root = self.tree.root();
        if !root.is_empty() && root != "/" {
            let up = parent(root).to_string();
            self.visit(up, cx);
        }
    }

    /// Goes to a folder the person chose and remembers the way back.
    pub(crate) fn visit(&mut self, path: String, cx: &mut Context<Self>) {
        let from = self.tree.root().to_string();
        if from == path {
            return self.refresh(cx);
        }
        if !from.is_empty() {
            self.visited.push(from);
            if self.visited.len() > VISITED {
                self.visited.remove(0);
            }
        }
        self.set_root(path, cx);
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.visited.pop() {
            self.set_root(path, cx);
        }
    }

    fn go_home(&mut self, cx: &mut Context<Self>) {
        if !self.tree.root().is_empty() {
            self.visit(self.home.clone(), cx);
        }
    }

    /// Makes the selected folder the top of the panel.
    fn enter_folder(&mut self, cx: &mut Context<Self>) {
        let folder = self.tree.cursor().filter(|entry| entry.opens_as_dir());
        if let Some(path) = folder.map(|entry| entry.path.clone()) {
            self.visit(path, cx);
        }
    }

    fn type_ahead(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let modifiers = key.modifiers;
        if self.edit.is_some() || modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let Some(text) = key.key_char.as_deref() else {
            return;
        };
        if text.chars().any(char::is_control) || (self.typed.is_empty() && text == " ") {
            return;
        }
        self.typed.push_str(text);
        // The same letter again cycles through the names starting with it.
        let mut letters = self.typed.chars();
        let first = letters.next();
        let repeated = letters.all(|c| Some(c) == first);
        let prefix = match first {
            Some(c) if repeated => c.to_string(),
            _ => self.typed.clone(),
        };
        if self.tree.find(&prefix) {
            self.reveal_cursor(cx);
        }
        self.typed_reset = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(900))
                .await;
            let _ = this.update(cx, |this, _| this.typed.clear());
        }));
        cx.stop_propagation();
    }

    fn start_path_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tree.root().is_empty() {
            return;
        }
        self.favorites_list = None;
        let root = self.display_path(self.tree.root());
        let input = cx.new(|cx| InputState::new(window, cx).default_value(root));
        input.update(cx, |state, cx| {
            state.focus(window, cx);
            let end = state.value().len();
            state.set_selected_range(0..end, cx);
        });
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    let typed = input.read(cx).value();
                    let resolve = if this.local {
                        local::resolve
                    } else {
                        paths::resolve
                    };
                    let path = resolve(&typed, this.tree.root(), &this.home);
                    this.path_edit = None;
                    window.focus(&this.focus, cx);
                    this.visit(path, cx);
                }
                InputEvent::Blur => {
                    this.path_edit = None;
                    cx.notify();
                }
                _ => {}
            },
        );
        self.path_edit = Some(PathEdit {
            input,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn start_edit(&mut self, naming: Naming, window: &mut Window, cx: &mut Context<Self>) {
        let (name, select) = match &naming {
            Naming::Rename { path } => {
                let name = file_name(path).to_string();
                // The stem is selected: typing keeps the extension.
                let stem = match name.rfind('.').filter(|at| *at > 0) {
                    Some(at) if !self.tree.entry(path).is_some_and(|e| e.opens_as_dir()) => at,
                    _ => name.len(),
                };
                (name, stem)
            }
            Naming::New { .. } => (String::new(), 0),
        };
        let input = cx.new(|cx| InputState::new(window, cx).default_value(name));
        input.update(cx, |state, cx| {
            state.focus(window, cx);
            state.set_selected_range(0..select, cx);
        });
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => {
                    this.finish_edit(true, window, cx);
                    window.focus(&this.focus, cx);
                }
                InputEvent::Blur => this.finish_edit(true, window, cx),
                _ => {}
            },
        );
        self.edit = Some(Edit {
            naming,
            input,
            _subscription: subscription,
        });
        if let Some(at) = self.editing_row() {
            self.scroll.scroll_to_item(at, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn editing_row(&self) -> Option<usize> {
        match &self.edit.as_ref()?.naming {
            Naming::Rename { path } => self.tree.row_of(path),
            Naming::New { .. } => self.tree.new_row(),
        }
    }

    fn finish_edit(&mut self, keep: bool, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = self.edit.take() else {
            return;
        };
        let name = edit.input.read(cx).value().to_string();
        let dir = match &edit.naming {
            Naming::Rename { path } => parent(path).to_string(),
            Naming::New { dir, .. } => dir.clone(),
        };
        if matches!(edit.naming, Naming::New { .. }) {
            self.tree.end_new();
        }
        cx.notify();
        let unchanged = matches!(&edit.naming, Naming::Rename { path } if file_name(path) == name);
        if !keep || name.is_empty() || unchanged {
            return;
        }
        if let Err(problem) = if self.local {
            mutations::check_name(&name)
        } else {
            paths::check_remote_name(&name)
        } {
            return self.fail(TransferKind::Other, name, problem.into(), cx);
        }
        let taken = self
            .tree
            .entries(&dir)
            .is_some_and(|entries| entries.iter().any(|e| e.name == name));
        if taken {
            let message = t!("Такое имя уже есть в этой папке").to_string();
            return self.fail(TransferKind::Other, name, message, cx);
        }
        let target = join(&dir, &name);
        let renamed_from = match &edit.naming {
            Naming::Rename { path } => Some(path.clone()),
            _ => None,
        };
        let local = self.local;
        let home = self.home.clone();
        let sftp = self.sftp.clone();
        cx.spawn(async move |this, cx| {
            let result = if local {
                let new_name = name.clone();
                cx.background_spawn(async move { mutations::edit(edit.naming, &new_name, &home) })
                    .await
            } else {
                match edit.naming {
                    Naming::Rename { path } => sftp.rename(path, target.clone()).await,
                    Naming::New { folder: true, .. } => sftp.create_dir(target.clone()).await,
                    Naming::New { folder: false, .. } => sftp.create_file(target.clone()).await,
                }
            };
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        if let Some(from) = renamed_from {
                            this.tree.renamed(&from, &target);
                        }
                        this.load_selecting(dir, Some(target), cx);
                    }
                    Err(error) => {
                        this.note_lost(&error);
                        this.fail(TransferKind::Other, name, error.to_string(), cx);
                        this.reload(&dir, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_new(&mut self, folder: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.tree.root().is_empty() || self.disconnected.is_some() {
            return;
        }
        let dir = self.tree.target_dir();
        if self.local && cfg!(windows) && dir == "/" {
            return;
        }
        if dir != self.tree.root() && !self.tree.is_open(&dir) {
            self.tree.expand(&dir);
            self.load(dir.clone(), cx);
        }
        self.tree.begin_new(&dir, folder);
        self.start_edit(Naming::New { dir, folder }, window, cx);
    }

    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.tree.cursor().map(|e| e.path.clone()) else {
            return;
        };
        if self.local && mutations::protected(&path, &self.home) {
            return;
        }
        if self.disconnected.is_none() {
            self.tree.select_only(&path);
            self.start_edit(Naming::Rename { path }, window, cx);
        }
    }

    fn display_path(&self, path: &str) -> String {
        if self.local && path != "/" {
            local::native(path).to_string_lossy().into_owned()
        } else {
            path.into()
        }
    }

    fn copy_path(&mut self, cx: &mut Context<Self>) {
        let mut paths = self.selected_paths();
        if paths.is_empty() {
            paths.push(self.tree.root().to_string());
        }
        cx.write_to_clipboard(ClipboardItem::new_string(
            paths
                .iter()
                .map(|p| self.display_path(p))
                .collect::<Vec<_>>()
                .join("\n"),
        ));
    }

    fn open_in_terminal(&mut self, cx: &mut Context<Self>) {
        let directory = self.tree.target_dir();
        if !directory.is_empty() {
            cx.emit(FilesEvent::OpenInTerminal { directory });
        }
    }

    fn fail(
        &mut self,
        kind: TransferKind,
        name: impl Into<SharedString>,
        message: String,
        cx: &mut Context<Self>,
    ) {
        let id = self.add_job(kind, name.into(), 0);
        self.set_job_state(id, TransferState::Failed(message), cx);
    }

    fn confirm_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.tree.selected_roots();
        if items.is_empty() || self.disconnected.is_some() {
            return;
        }
        if self.local {
            return self.confirm_trash(items, window, cx);
        }
        let title = match items.as_slice() {
            [one] => t!("Удалить «{}»?", one.name),
            many => t!(
                "Удалить {}?",
                plural!(many.len(), "объект", "объекта", "объектов")
            ),
        };
        // Folders are counted while the question is on screen.
        let count = Rc::new(Cell::new(None::<usize>));
        let folders: Vec<Rc<FileEntry>> = items
            .iter()
            .filter(|e| e.kind == FileKind::Dir)
            .cloned()
            .collect();
        let plain = items.len() - folders.len();
        self.count_inside(folders.clone(), plain, count.clone(), window, cx);

        let server = self.server.clone();
        let production = self.production;
        let has_folders = !folders.is_empty();
        let this = cx.entity().downgrade();
        let delete = Choice::new(
            "delete",
            t!("Удалить"),
            Look::Danger,
            move |window, cx| {
                let items = items.clone();
                let _ = this.update(cx, |this, cx| this.delete(items, window, cx));
            },
        );
        let question = Question::new(title, vec![Choice::cancel(), delete]).body(move |_, cx| {
            let total = match count.get() {
                None => t!("Считаем объекты…").to_string(),
                Some(n) if n >= jobs::COUNT_LIMIT => {
                    t!("Будет удалено больше {} объектов.", jobs::COUNT_LIMIT)
                }
                Some(n) => t!(
                    "Будет удалено: {}.",
                    plural!(n, "объект", "объекта", "объектов")
                ),
            };
            let inside = if has_folders {
                t!(" Папки удаляются со всем содержимым.")
            } else {
                ""
            };
            view::delete_body(&server, production, &total, inside, cx)
        });
        // The focus starts on "Отмена", so a stray Enter deletes nothing.
        question.open(window, cx);
    }
}
