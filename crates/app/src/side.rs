//! What stands beside a tab's terminal and in its place: the files, the
//! snippets and one remote file, in the editor or followed as a log.

use crate::docker::DockerPanel;
use crate::docker_log::ContainerLog;
use crate::logs::{LogEvent, LogView};
use crate::session::{SessionTab, TabEvent};
use boxfish_core::{model::Environment, ssh::Sftp, versions::Versions};
use boxfish_files::{
    EditorEvent, FilesEvent, FilesPanel, MAX_WIDTH, MIN_WIDTH, RemoteEditor, TransferState,
    cd_command,
};
use boxfish_tools::Snippets;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        spinner::Spinner,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

/// What the terminal keeps when the pane is dragged wide.
const TERMINAL_MIN: f32 = 360.;
/// The card of an agent with its margins: it goes beside the pane, not on it.
const CARD_ROOM: f32 = 480.;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pane {
    Files,
    Docker,
    Snippets,
}

/// The width the pane gets in a window of this width.
pub fn pane_width(wanted: f32, window: f32, card: bool) -> f32 {
    let mut most = (window - TERMINAL_MIN).min(MAX_WIDTH);
    if card {
        most = most.min(window - CARD_ROOM);
    }
    wanted.min(most).max(MIN_WIDTH)
}

#[derive(Default)]
pub struct Side {
    pub pane: Option<Pane>,
    pub files: Option<Entity<FilesPanel>>,
    pub computer: Option<Entity<FilesPanel>>,
    watch_computer: Option<Subscription>,
    /// The host is no longer in the list: there is nowhere to keep its folders.
    removed: bool,
    pub paired: bool,
    split_width: Option<f32>,
    pub files_error: Option<SharedString>,
    pub snippets: Option<Entity<Snippets>>,
    pub editor: Option<Entity<RemoteEditor>>,
    /// The file that is followed. There is either this or the editor.
    pub log: Option<Entity<LogView>>,
    /// The editor or the log is on the screen instead of the terminal.
    pub file_shown: bool,
    /// The containers of the server, once asked for.
    pub docker: Option<Entity<DockerPanel>>,
    /// The log of a container; while there is one it is on the screen.
    pub container: Option<Entity<ContainerLog>>,
    pub(crate) watch_docker: Option<Subscription>,
    pub(crate) watch_container: Option<Subscription>,
    /// The looks at the containers.
    pub(crate) looking: Option<gpui_kit::Task<()>>,
    /// The files and the text belong to an address the host no longer has.
    pub stale: bool,
    /// An agent's card is up.
    pub card: bool,
    /// Tunnels of this host that are on.
    pub tunnels: usize,
    /// SFTP of the connection the tab has now.
    sftp: Option<Sftp>,
    opening: Option<gpui_kit::Task<()>>,
    watch_files: Option<Subscription>,
    watch_editor: Option<Subscription>,
    watch_log: Option<Subscription>,
}

fn paired_width(wanted: Option<f32>, window: f32) -> f32 {
    let min = 320_f32.min(window / 2.);
    wanted.unwrap_or(window / 2.).clamp(min, window - min)
}

impl Side {
    pub fn has_file(&self) -> bool {
        self.editor.is_some() || self.log.is_some()
    }
}

/// The edge of the pane while it is dragged.
struct PaneEdge;

impl Render for PaneEdge {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl SessionTab {
    fn pair_files(&mut self, show: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.side.paired == show {
            return;
        }
        let Some(files) = self.side.files.clone() else {
            return;
        };
        if show {
            self.show_file(false, window, cx);
            self.search_open = false;
            if let Some(local) = &self.side.computer {
                local.update(cx, |local, cx| local.refresh_visible(cx));
            } else {
                let Some(home) = std::env::home_dir() else {
                    return;
                };
                self.side.computer =
                    Some(files.update(cx, |files, cx| cx.new(|cx| files.computer(&home, cx))));
            }
            self.watch_computer(cx);
        }
        self.side.paired = show;
        let peer = self.side.computer.as_ref().filter(|_| show);
        files.update(cx, |files, cx| files.pair(peer, cx));
        if let Some(local) = peer {
            local.update(cx, |local, cx| local.pair(Some(&files), cx));
            window.focus(&local.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// Marks of this computer's folders are kept by the window.
    fn watch_computer(&mut self, cx: &mut Context<Self>) {
        let Some(local) = &self.side.computer else {
            return;
        };
        let folders = self.look.local_favorites.clone();
        local.update(cx, |local, cx| local.set_favorites(Some(folders), cx));
        self.side.watch_computer = Some(cx.subscribe(local, |_, _, event, cx| {
            if let FilesEvent::Favorite { path, on } = event {
                cx.emit(TabEvent::Favorite {
                    local: true,
                    path: path.clone(),
                    on: *on,
                });
            }
        }));
    }

    /// The marked folders of this tab's server.
    fn favorites(&self) -> Option<Vec<String>> {
        (!self.side.removed).then(|| self.host.favorite_folders.clone())
    }

    pub(crate) fn host_removed(&mut self, cx: &mut Context<Self>) {
        self.side.removed = true;
        if let Some(files) = &self.side.files {
            files.update(cx, |files, cx| files.set_favorites(None, cx));
        }
    }

    pub fn toggle_pane(&mut self, pane: Pane, window: &mut Window, cx: &mut Context<Self>) {
        // The host's files would pass for the container's.
        if pane == Pane::Files && self.inside.is_some() {
            return;
        }
        self.pair_files(false, window, cx);
        let before = self.side.pane;
        self.side.pane = (before != Some(pane)).then_some(pane);
        if self.side.pane == Some(Pane::Files) && self.side.files.is_none() {
            self.open_sftp(window, cx);
        }
        if self.side.pane == Some(Pane::Docker) {
            self.docker_panel(window, cx);
        }
        // The pane that goes away may hold the focus, and keys die with it.
        if before.is_some() {
            self.focus_content(window, cx);
        }
        cx.notify();
    }

    /// Opens SFTP on the tab's connection and hands it to whoever needs it.
    fn open_sftp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session().cloned() else {
            self.side.files_error = Some(t!("Нет соединения с сервером").into());
            return cx.notify();
        };
        self.side.files_error = None;
        let opening = session.sftp();
        self.side.opening = Some(cx.spawn_in(window, async move |this, cx| {
            let result = opening.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.side.opening = None;
                match result {
                    Ok(sftp) => this.use_sftp(sftp, window, cx),
                    Err(error) => {
                        let text = crate::app::capitalized(&error.to_string());
                        this.side.files_error = Some(text.into());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn use_sftp(&mut self, sftp: Sftp, window: &mut Window, cx: &mut Context<Self>) {
        if self.side.stale {
            return;
        }
        self.side.sftp = Some(sftp.clone());
        if let Some(editor) = &self.side.editor {
            editor.update(cx, |editor, cx| editor.set_sftp(sftp.clone(), window, cx));
        }
        if let Some(log) = &self.side.log {
            log.update(cx, |log, cx| log.set_sftp(Some(sftp.clone()), cx));
        }
        match &self.side.files {
            Some(files) => files.update(cx, |files, cx| files.set_sftp(sftp, cx)),
            None => {
                let name = self.host.name.clone();
                let production = self.host.environment == Environment::Production;
                let external = self.look.editor.clone();
                let versions = self.versions();
                let sort = self.look.files_sort;
                let favorites = self.favorites();
                let files = cx.new(|cx| {
                    let mut files = FilesPanel::new(sftp, name, production, window, cx);
                    files.set_external_editor(external, cx);
                    files.set_versions(versions);
                    files.set_sort(sort, cx);
                    files.set_favorites(favorites, cx);
                    files
                });
                self.side.watch_files = Some(cx.subscribe_in(&files, window, Self::on_files_event));
                self.side.files = Some(files);
            }
        }
    }

    fn on_files_event(
        &mut self,
        _: &Entity<FilesPanel>,
        event: &FilesEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FilesEvent::ShowComputer => self.pair_files(true, window, cx),
            FilesEvent::Open { path } => self.open_file(path.clone(), window, cx),
            FilesEvent::Follow { path } => self.follow_log(path.clone(), window, cx),
            FilesEvent::OpenInTerminal { directory } => {
                if !self.is_live() || self.side.stale {
                    let text = t!("Терминал отключён: перейти в папку негде.");
                    return cx.emit(TabEvent::Problem(text.into()));
                }
                self.pair_files(false, window, cx);
                // Typed, not run: Enter stays with the person.
                let line = cd_command(directory);
                self.side.file_shown = false;
                self.terminal
                    .update(cx, |terminal, cx| terminal.paste_text(&line, cx));
                self.focus_content(window, cx);
                cx.notify();
            }
            FilesEvent::ChooseEditor => cx.emit(TabEvent::ChooseEditor),
            FilesEvent::Sorted(sort) => cx.emit(TabEvent::FilesSort(*sort)),
            FilesEvent::Favorite { path, on } => cx.emit(TabEvent::Favorite {
                local: false,
                path: path.clone(),
                on: *on,
            }),
            FilesEvent::Written { path } => {
                if let Some(editor) = &self.side.editor {
                    editor.update(cx, |editor, cx| {
                        if editor.path() == path {
                            editor.file_written(window, cx);
                        }
                    });
                }
            }
            FilesEvent::Reconnect => match self.is_live() {
                true => self.open_sftp(window, cx),
                false => self.start(window, cx),
            },
        }
    }

    /// Where old contents of this server's files are kept.
    fn versions(&self) -> Option<Versions> {
        let (dir, on) = self.look.versions.as_ref()?;
        let host = &self.host;
        // The address and not the host's id: a server opened without being
        // saved finds its versions again too.
        let server = format!("{}@{}:{}", host.user, host.address, host.port);
        Some(Versions::new(dir, &server, *on))
    }

    pub fn versions_changed(&mut self, cx: &mut Context<Self>) {
        let versions = self.versions();
        if let Some(files) = &self.side.files {
            files.update(cx, |files, _| files.set_versions(versions.clone()));
        }
        if let Some(editor) = &self.side.editor {
            editor.update(cx, |editor, _| editor.set_versions(versions));
        }
    }

    /// One file at a time: unsaved text is asked about before another opens.
    pub fn open_file(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.side.editor.clone() {
            let (same, dirty) = {
                let editor = editor.read(cx);
                (editor.path() == path, editor.is_dirty())
            };
            if same || dirty {
                self.show_file(true, window, cx);
                if !same {
                    editor.update(cx, |editor, cx| editor.request_close(window, cx));
                }
                return;
            }
        }
        let Some(sftp) = self.side.sftp.clone() else {
            return;
        };
        let name = self.host.name.clone();
        let production = self.host.environment == Environment::Production;
        let versions = self.versions();
        let editor = cx.new(|cx| {
            let mut editor = RemoteEditor::new(sftp, path, name, production, window, cx);
            editor.set_versions(versions);
            editor
        });
        self.side.watch_editor = Some(cx.subscribe_in(&editor, window, Self::on_editor_event));
        self.side.editor = Some(editor);
        self.side.log = None;
        self.side.watch_log = None;
        self.show_file(true, window, cx);
    }

    /// Shows the end of a file and what is added to it, in place of the editor.
    pub fn follow_log(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.side.editor.clone()
            && editor.read(cx).is_dirty()
        {
            self.show_file(true, window, cx);
            return editor.update(cx, |editor, cx| editor.request_close(window, cx));
        }
        let same = |log: &Entity<LogView>| log.read(cx).path() == path;
        if !self.side.log.as_ref().is_some_and(same) {
            let sftp = self.side.sftp.clone();
            let config = self.terminal_config();
            let log = cx.new(|cx| LogView::new(sftp, path, config, window, cx));
            self.side.watch_log = Some(cx.subscribe_in(&log, window, Self::on_log_event));
            self.side.log = Some(log);
        }
        self.side.editor = None;
        self.side.watch_editor = None;
        self.show_file(true, window, cx);
        cx.emit(TabEvent::Changed);
    }

    fn on_log_event(
        &mut self,
        log: &Entity<LogView>,
        event: &LogEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.side.log.as_ref() != Some(log) {
            return;
        }
        match event {
            LogEvent::Close => {
                self.side.log = None;
                self.side.watch_log = None;
                self.show_file(false, window, cx);
            }
            LogEvent::ShowTerminal => self.show_file(false, window, cx),
            LogEvent::Download => {
                let path = log.read(cx).path().to_string();
                if let Some(files) = &self.side.files {
                    files.update(cx, |files, cx| files.download_file(path, window, cx));
                }
            }
        }
    }

    fn on_editor_event(
        &mut self,
        editor: &Entity<RemoteEditor>,
        event: &EditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.side.editor.as_ref() != Some(editor) {
            return;
        }
        match event {
            EditorEvent::Close => {
                self.side.editor = None;
                self.side.watch_editor = None;
                self.side.file_shown = false;
                self.drop_stale(window, cx);
                self.focus_content(window, cx);
            }
            EditorEvent::Download { path } => {
                if let Some(files) = &self.side.files {
                    let path = path.clone();
                    files.update(cx, |files, cx| files.download_file(path, window, cx));
                }
            }
            EditorEvent::DirtyChanged(_) => cx.emit(TabEvent::Changed),
            EditorEvent::Saved { .. } => {
                if let Some(files) = &self.side.files {
                    files.update(cx, |files, cx| files.refresh(cx));
                }
            }
        }
        cx.notify();
    }

    pub fn show_file(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if on {
            self.pair_files(false, window, cx);
        }
        // Whatever is asked for, the log of a container gives way to it.
        self.close_container();
        if let Some(panel) = &self.side.docker {
            panel.update(cx, |panel, cx| panel.select(None, cx));
        }
        self.side.file_shown = on && self.side.has_file();
        if self.side.file_shown {
            self.search_open = false;
        }
        self.focus_content(window, cx);
        cx.notify();
    }

    /// What closing the tab would lose, in words for the person.
    pub fn losses(&self, cx: &App) -> Vec<String> {
        let mut lost = Vec::new();
        if let Some(editor) = &self.side.editor {
            let editor = editor.read(cx);
            if editor.is_dirty() {
                let path = editor.path();
                let name = path.rsplit('/').next().unwrap_or(path);
                lost.push(t!("несохранённые правки в файле «{name}»", name = name));
            }
        }
        if let Some(files) = &self.side.files {
            let files = files.read(cx);
            if files.has_unsent_changes() {
                lost.push(
                    t!("изменения из внешнего редактора, не отправленные на сервер").to_string(),
                );
            }
            let running = files
                .transfers()
                .iter()
                .filter(|transfer| transfer.state == TransferState::Running)
                .count();
            if running > 0 {
                lost.push(t!(
                    "незаконченные передачи файлов: {running}",
                    running = running
                ));
            }
        }
        lost
    }

    /// The name or the environment of the host changed.
    pub fn rename_side(&mut self, cx: &mut Context<Self>) {
        let name = self.host.name.clone();
        let production = self.host.environment == Environment::Production;
        let favorites = self.favorites();
        if let Some(files) = &self.side.files {
            files.update(cx, |files, cx| {
                files.set_server(name.clone(), production, cx);
                files.set_favorites(favorites, cx);
            });
        }
        if let Some(editor) = &self.side.editor {
            editor.update(cx, |editor, cx| editor.set_server(name, production, cx));
        }
    }

    /// Before connecting again. `moved` means another server from now on: what
    /// was opened on the old one must never be written there.
    pub(crate) fn side_reconnects(&mut self, moved: bool, cx: &mut Context<Self>) {
        self.drop_sftp(cx);
        self.side.opening = None;
        self.side.files_error = None;
        if !moved {
            return self.sync_docker(cx);
        }
        self.drop_docker();
        if self.side.pane == Some(Pane::Docker) {
            self.side.pane = None;
        }
        if self.losses(cx).is_empty() {
            self.forget_files();
        } else {
            self.side.stale = true;
            if let Some(files) = &self.side.files {
                let reason = t!("Открыто на прежнем адресе хоста").into();
                files.update(cx, |files, cx| files.set_disconnected(Some(reason), cx));
            }
        }
    }

    fn forget_files(&mut self) {
        self.side.paired = false;
        self.side.computer = None;
        self.side.watch_computer = None;
        self.side.files = None;
        self.side.watch_files = None;
        self.side.editor = None;
        self.side.watch_editor = None;
        self.side.log = None;
        self.side.watch_log = None;
        self.side.file_shown = false;
        self.side.stale = false;
    }

    /// Lets go of the old server's files once nothing of the person's is there.
    fn drop_stale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.side.stale && self.losses(cx).is_empty() {
            self.forget_files();
            if self.side.pane == Some(Pane::Files) && self.is_live() {
                self.open_sftp(window, cx);
            }
        }
    }

    /// The shell is up: files and text continue on this connection.
    pub(crate) fn side_live(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_docker(cx);
        let needed = self.side.files.is_some()
            || self.side.has_file()
            || self.side.pane == Some(Pane::Files);
        if needed && !self.side.stale {
            self.open_sftp(window, cx);
        }
    }

    fn drop_sftp(&mut self, cx: &mut Context<Self>) {
        self.side.sftp = None;
        if let Some(log) = &self.side.log {
            log.update(cx, |log, cx| log.set_sftp(None, cx));
        }
    }

    pub(crate) fn side_lost(&mut self, reason: &str, cx: &mut Context<Self>) {
        self.drop_sftp(cx);
        self.sync_docker(cx);
        if let Some(files) = &self.side.files {
            let reason = SharedString::from(reason.to_string());
            files.update(cx, |files, cx| files.set_disconnected(Some(reason), cx));
        }
    }

    /// The buttons at the right end of the session header.
    pub(crate) fn pane_buttons(&self, narrow: bool, cx: &Context<Self>) -> impl IntoElement {
        let toggle = |id: &'static str, pane: Pane, icon: Icon, label: &'static str| {
            Button::new(id)
                .ghost()
                .small()
                .flex_none()
                .icon(icon)
                .selected(self.side.pane == Some(pane))
                .accessibility_label(label)
                .map(|button| match narrow {
                    true => button.tooltip(label),
                    false => button.label(label),
                })
                .on_click(
                    cx.listener(move |this, _, window, cx| this.toggle_pane(pane, window, cx)),
                )
        };
        let name = |path: &str| path.rsplit('/').next().unwrap_or(path).to_string();
        let edited = self.side.editor.as_ref().map(|editor| {
            let editor = editor.read(cx);
            match editor.is_dirty() {
                true => format!("● {}", name(editor.path())),
                false => name(editor.path()),
            }
        });
        let followed = self.side.log.as_ref();
        let followed = followed.map(|log| name(log.read(cx).path()));
        let file = edited.or(followed).map(|name| {
            let shown = self.side.file_shown;
            let label = match shown {
                true => t!("Показать терминал").to_string(),
                false => name,
            };
            Button::new("show-file")
                .ghost()
                .small()
                .min_w_0()
                .max_w(px(if narrow { 180. } else { 260. }))
                .icon(Icon::new(match shown {
                    true => IconName::Terminal,
                    false => IconName::FileText,
                }))
                .accessibility_label(label.clone())
                .child(div().min_w_0().truncate().child(label))
                .on_click(
                    cx.listener(move |this, _, window, cx| this.show_file(!shown, window, cx)),
                )
        });
        h_flex()
            .flex_none()
            .gap_1()
            .children(file)
            .children(self.side.paired.then(|| {
                Button::new("files-terminal")
                    .small()
                    .ghost()
                    .flex_none()
                    .icon(Icon::new(IconName::Terminal))
                    .label(t!("Терминал"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.pair_files(false, window, cx);
                        this.focus_content(window, cx);
                    }))
            }))
            .children(self.inside.is_none().then(|| {
                toggle(
                    "pane-files",
                    Pane::Files,
                    Icon::new(IconName::Folder),
                    t!("Файлы"),
                )
            }))
            .child(toggle(
                "pane-docker",
                Pane::Docker,
                // The whale is a proper name: the same in every language.
                Icon::default().path(crate::assets::WHALE),
                "Docker",
            ))
            .child(toggle(
                "pane-snippets",
                Pane::Snippets,
                Icon::new(IconName::CodeXml),
                t!("Сниппеты"),
            ))
    }

    /// The pane itself with its draggable edge.
    pub(crate) fn side_pane(&self, window: &Window, cx: &Context<Self>) -> Option<AnyElement> {
        let pane = self.side.pane?;
        let theme = cx.theme();
        let width = self.pane_width(window);
        let content = match pane {
            Pane::Docker => self
                .side
                .docker
                .clone()
                .map_or_else(|| Empty.into_any_element(), |view| view.into_any_element()),
            Pane::Snippets => self
                .side
                .snippets
                .clone()
                .map_or_else(|| Empty.into_any_element(), |view| view.into_any_element()),
            Pane::Files => match (&self.side.files, &self.side.files_error) {
                (Some(files), _) => files.clone().into_any_element(),
                (None, Some(error)) => v_flex()
                    .id("files-failed")
                    .test_support()
                    .p_4()
                    .gap_3()
                    .text_color(theme.muted_foreground)
                    .child(error.clone())
                    .child(
                        h_flex().child(Button::new("files-retry").label(t!("Повторить")).on_click(
                            cx.listener(|this, _, window, cx| match this.is_live() {
                                true => this.open_sftp(window, cx),
                                false => this.start(window, cx),
                            }),
                        )),
                    )
                    .into_any_element(),
                (None, None) => h_flex()
                    .id("files-opening")
                    .test_support()
                    .p_4()
                    .gap_2()
                    .text_color(theme.muted_foreground)
                    .child(Spinner::new().small())
                    .child(t!("Открываю файлы…"))
                    .into_any_element(),
            },
        };
        Some(
            h_flex()
                .id("side-pane")
                .test_support()
                .flex_none()
                .w(px(width))
                .h_full()
                .items_stretch()
                .border_l_1()
                .border_color(theme.border)
                .child(
                    div()
                        .id("pane-edge")
                        .test_support()
                        .flex_none()
                        .w(px(5.))
                        .h_full()
                        .cursor_col_resize()
                        .hover(|this| this.bg(theme.border))
                        .on_drag(PaneEdge, |_, _, _, cx| cx.new(|_| PaneEdge)),
                )
                .child(div().flex_1().min_w_0().h_full().child(content))
                .into_any_element(),
        )
    }

    pub fn pane_width(&self, window: &Window) -> f32 {
        let window = f32::from(window.viewport_size().width);
        if self.side.paired {
            paired_width(self.side.split_width, window)
        } else {
            pane_width(self.look.side_width, window, self.side.card)
        }
    }

    /// The terminal or the editor, and the pane beside it.
    pub(crate) fn split(
        &self,
        pane: bool,
        window: &Window,
        cx: &Context<Self>,
        main: AnyElement,
    ) -> Div {
        h_flex()
            .flex_1()
            .min_h_0()
            .items_stretch()
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<PaneEdge>, window, cx| {
                    let wanted = f32::from(event.bounds.right() - event.event.position.x);
                    let width = f32::from(window.viewport_size().width);
                    if this.side.paired {
                        this.side.split_width = Some(paired_width(Some(wanted), width).round());
                        return cx.notify();
                    }
                    let width = pane_width(wanted, width, false).round();
                    if width != this.look.side_width {
                        cx.emit(TabEvent::SideWidth(width));
                    }
                }),
            )
            .child(match &self.side.computer {
                Some(local) if pane && self.side.paired => div()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .child(local.clone())
                    .into_any_element(),
                _ => main,
            })
            .children(pane.then(|| self.side_pane(window, cx)).flatten())
    }
}

#[cfg(test)]
mod tests {
    use super::{paired_width, pane_width};

    #[test]
    fn computer_and_server_share_the_window() {
        for width in [640., 720., 1100., 1440.] {
            assert_eq!(paired_width(None, width), width / 2.);
            assert_eq!(paired_width(Some(0.), width), 320.);
            assert_eq!(paired_width(Some(width), width), width - 320.);
        }
    }

    #[test]
    fn the_pane_stays_within_its_limits_and_leaves_room() {
        assert_eq!(pane_width(310., 1180., false), 310.);
        assert_eq!(pane_width(900., 1180., false), 600.);
        assert_eq!(pane_width(100., 1180., false), 240.);
        // 720: the terminal keeps 360, and beside a card the pane its least.
        assert_eq!(pane_width(600., 720., false), 360.);
        assert_eq!(pane_width(600., 720., true), 240.);
        assert_eq!(pane_width(600., 1180., true), 600.);
    }
}
