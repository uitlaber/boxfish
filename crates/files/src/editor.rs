//! A text file from the server, edited in place and saved back over SFTP.

use crate::dialogs::{Choice, Look, Question};
use crate::diff::{Diff, compare};
use crate::paths::{self, file_name};
use crate::remote::{self, Expect, Keep, Saved, Stamp};
use crate::text::{self, Format, NotText};
use boxfish_core::ssh::{Sftp, SshError};
use boxfish_core::versions::Versions;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, Theme,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState, InputEvent, TabSize},
        tooltip::Tooltip,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::sync::Arc;

/// Larger files are not opened as text.
pub const EDITOR_LIMIT: u64 = 5 * 1024 * 1024;

const CONTEXT: &str = "BoxfishEditor";

actions!(
    boxfish_editor,
    [
        /// Writes the text to the server.
        SaveFile,
        /// Closes the editor, asking first if something is unsaved.
        CloseFile,
    ]
);

/// The file may have grown since it was opened.
const CONFLICT_LIMIT: u64 = 50 * 1024 * 1024;

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(primary!("s"), SaveFile, Some(CONTEXT)),
        KeyBinding::new(primary!("w"), CloseFile, Some(CONTEXT)),
    ]);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorEvent {
    /// The editor can be taken off the screen.
    Close,
    /// The file is not text (or too large) and the person wants to save it;
    /// see [`crate::FilesPanel::download_file`].
    Download {
        path: String,
    },
    /// The dot appeared or went away.
    DirtyChanged(bool),
    Saved {
        path: String,
    },
}

/// What the editor is showing.
#[derive(Debug, Clone, PartialEq)]
pub enum EditorStatus {
    Loading,
    Ready,
    /// Not UTF-8 text.
    NotText,
    TooLarge,
    Failed(SshError),
}

struct Document {
    input: Entity<EditorState>,
    format: Format,
    stamp: Stamp,
    /// The text the server is known to have.
    saved: String,
    _subscription: Subscription,
}

pub struct RemoteEditor {
    sftp: Sftp,
    path: String,
    /// The path with links followed: what is read and written.
    real: String,
    server: SharedString,
    production: bool,
    focus: FocusHandle,
    status: EditorStatus,
    not_text: NotText,
    document: Option<Document>,
    dirty: bool,
    saving: bool,
    close_when_saved: bool,
    /// The next load leaves the focus where it is.
    quiet: bool,
    versions: Option<Versions>,
    error: Option<SharedString>,
    load: Option<Task<()>>,
    _theme: Subscription,
}

impl EventEmitter<EditorEvent> for RemoteEditor {}

impl Focusable for RemoteEditor {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.document {
            Some(document) => document.input.read(cx).focus_handle(cx),
            None => self.focus.clone(),
        }
    }
}

/// The token syntect knows a file by.
fn language_for(name: &str) -> String {
    let lower = name.to_lowercase();
    match lower.as_str() {
        "dockerfile" => return "dockerfile".into(),
        "makefile" => return "make".into(),
        "nginx.conf" => return "nginx".into(),
        ".bashrc" | ".bash_profile" | ".profile" | ".zshrc" => return "bash".into(),
        _ if lower == ".env" || lower.starts_with(".env.") => return "bash".into(),
        _ => {}
    }
    match lower.rsplit_once('.') {
        Some((_, "conf" | "service" | "cfg")) => "ini".into(),
        Some((_, extension)) => extension.into(),
        None => "text".into(),
    }
}

/// Tabs or spaces, and how many, judged by the file itself.
fn indentation(text: &str) -> TabSize {
    let mut tabs = 0;
    let mut spaces = 0;
    let mut narrowest = usize::MAX;
    for line in text.lines().take(2000) {
        if line.starts_with('\t') {
            tabs += 1;
        } else {
            let width = line.len() - line.trim_start_matches(' ').len();
            if width >= 2 && width < line.len() {
                spaces += 1;
                narrowest = narrowest.min(width);
            }
        }
    }
    let hard_tabs = tabs > spaces;
    TabSize {
        tab_size: if !hard_tabs && narrowest == 2 { 2 } else { 4 },
        hard_tabs,
    }
}

/// The editor paints its own background and line number column from the
/// highlight theme; they are made to match the application's theme.
pub(crate) fn match_theme(cx: &mut App) {
    let background = cx.theme().background;
    // A faint shade of the theme's selection colour.
    let line = cx.theme().accent.opacity(0.4);
    let style = &cx.theme().highlight_theme.style;
    if style.editor_background == Some(background)
        && style.editor_gutter_background == Some(background)
        && style.editor_active_line == Some(line)
    {
        return;
    }
    Theme::update(cx, |theme| {
        let mut highlight = (*theme.highlight_theme).clone();
        highlight.style.editor_background = Some(background);
        highlight.style.editor_gutter_background = Some(background);
        highlight.style.editor_active_line = Some(line);
        theme.highlight_theme = Arc::new(highlight);
    });
}

impl RemoteEditor {
    pub fn new(
        sftp: Sftp,
        path: impl Into<String>,
        server: impl Into<SharedString>,
        production: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let path = path.into();
        match_theme(cx);
        let theme = cx.observe_global::<Theme>(|_, cx| match_theme(cx));
        let mut this = Self {
            _theme: theme,
            sftp,
            real: path.clone(),
            path,
            server: server.into(),
            production,
            focus: cx.focus_handle(),
            status: EditorStatus::Loading,
            not_text: NotText::default(),
            document: None,
            dirty: false,
            saving: false,
            close_when_saved: false,
            quiet: false,
            versions: None,
            error: None,
            load: None,
        };
        this.reload(window, cx);
        this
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

    /// Where the old contents of the file are kept on every save.
    pub fn set_versions(&mut self, versions: Option<Versions>) {
        self.versions = versions;
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn status(&self) -> &EditorStatus {
        &self.status
    }

    /// Whether there are changes the server does not have.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn is_saving(&self) -> bool {
        self.saving
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    /// The text being edited, with `\n` line ends for a CRLF file.
    pub fn text(&self, cx: &App) -> Option<String> {
        let document = self.document.as_ref()?;
        Some(document.input.read(cx).value().to_string())
    }

    /// Continues on a new connection; the text stays.
    pub fn set_sftp(&mut self, sftp: Sftp, window: &mut Window, cx: &mut Context<Self>) {
        self.sftp = sftp;
        self.saving = false;
        self.error = None;
        if self.document.is_none() {
            self.reload(window, cx);
        }
        cx.notify();
    }

    fn set_dirty(&mut self, dirty: bool, cx: &mut Context<Self>) {
        if self.dirty != dirty {
            self.dirty = dirty;
            cx.emit(EditorEvent::DirtyChanged(dirty));
        }
        cx.notify();
    }

    /// The file was written by another way than this editor. Typed text stays:
    /// saving it asks about the change.
    pub fn file_written(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dirty && !self.saving {
            self.quiet = true;
            self.reload(window, cx);
        }
    }

    /// Reads the file again, dropping whatever was typed.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.status = EditorStatus::Loading;
        self.document = None;
        self.error = None;
        self.saving = false;
        self.set_dirty(false, cx);
        if !self.quiet {
            window.focus(&self.focus, cx);
        }
        let sftp = self.sftp.clone();
        let path = self.path.clone();
        self.load = Some(cx.spawn_in(window, async move |this, cx| {
            let fetched = async {
                let entry = remote::resolve_link(&sftp, &path).await?;
                let data = sftp.read_file(entry.path.clone(), EDITOR_LIMIT).await?;
                Ok::<_, SshError>((Stamp::from(&entry), entry.path, data))
            }
            .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let quiet = std::mem::take(&mut this.quiet);
                match fetched {
                    Ok((stamp, real, data)) => {
                        this.real = real;
                        match text::decode(&data) {
                            Ok((text, format)) => {
                                this.show(text, format, stamp, window, cx);
                                if !quiet && let Some(document) = &this.document {
                                    let input = document.input.clone();
                                    input.update(cx, |state, cx| state.focus(window, cx));
                                }
                            }
                            Err(problem) => {
                                this.not_text = problem;
                                this.status = EditorStatus::NotText;
                            }
                        }
                    }
                    Err(SshError::TooLarge { .. }) => this.status = EditorStatus::TooLarge,
                    Err(error) => this.status = EditorStatus::Failed(error),
                }
                cx.notify();
            });
        }));
    }

    fn show(
        &mut self,
        text: String,
        format: Format,
        stamp: Stamp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let language = language_for(file_name(&self.path));
        let tab = indentation(&text);
        let input = cx.new(|cx| {
            EditorState::new(window, cx)
                .language(language)
                .line_number(true)
                .soft_wrap(false)
                .tab_size(tab)
                .default_value(text.clone())
        });
        let subscription = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(document) = &this.document
            {
                let dirty = *input.read(cx).text() != document.saved.as_str();
                this.set_dirty(dirty, cx);
            }
        });
        self.document = Some(Document {
            input,
            format,
            stamp,
            saved: text,
            _subscription: subscription,
        });
        self.status = EditorStatus::Ready;
    }

    /// Ctrl+S (Cmd+S on macOS). Does nothing when there is nothing to save.
    pub fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = &self.document else {
            return;
        };
        if self.dirty {
            let known = text::encode(&document.saved, document.format);
            let expect = Expect::Unchanged(document.stamp, remote::print_of(&known));
            self.write(expect, false, window, cx);
        }
    }

    fn write(
        &mut self,
        expect: Expect,
        in_place: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(document) = &self.document else {
            return;
        };
        if self.saving {
            return;
        }
        let text = document.input.read(cx).value().to_string();
        let data = text::encode(&text, document.format);
        self.saving = true;
        self.error = None;
        cx.notify();
        let keep = Keep::new(&self.versions, cx.background_executor());
        let work = remote::save(
            self.sftp.clone(),
            self.real.clone(),
            data,
            expect,
            in_place,
            keep,
        );
        cx.spawn_in(window, async move |this, cx| {
            let outcome = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match outcome {
                    Saved::Done(stamp) => this.saved(text, stamp, cx),
                    Saved::Changed => this.look_at_conflict(window, cx),
                    Saved::NeedsInPlace => this.ask_in_place(expect, window, cx),
                    Saved::Failed(error) => {
                        this.close_when_saved = false;
                        this.error = Some(
                            match error {
                                SshError::PermissionDenied(_) => {
                                    t!("Не сохранено: нет прав на запись этого файла. Правки остались в редакторе.").to_string()
                                }
                                other => t!("Не сохранено: {other}. Правки остались в редакторе.", other = other),
                            }
                            .into(),
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn saved(&mut self, text: String, stamp: Stamp, cx: &mut Context<Self>) {
        let Some(document) = &mut self.document else {
            return;
        };
        document.saved = text;
        document.stamp = stamp;
        // Typing may have gone on while the file was being written.
        let dirty = *document.input.read(cx).text() != document.saved.as_str();
        self.set_dirty(dirty, cx);
        cx.emit(EditorEvent::Saved {
            path: self.path.clone(),
        });
        if std::mem::take(&mut self.close_when_saved) && !dirty {
            cx.emit(EditorEvent::Close);
        }
    }

    /// Fetches what is on the server now, to show it against the text here.
    fn look_at_conflict(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = &self.document else {
            return;
        };
        let text = document.input.read(cx).value().to_string();
        let mine = text::encode(&text, document.format);
        let (sftp, real) = (self.sftp.clone(), self.real.clone());
        // Nothing else may start before the answer.
        self.saving = true;
        cx.spawn_in(window, async move |this, cx| {
            let theirs = remote::look(&sftp, &real, CONFLICT_LIMIT).await;
            let shown = match theirs {
                // The same text got there by another way: nothing to ask about.
                Ok(Some((stamp, theirs))) if theirs == mine => {
                    let _ = this.update(cx, |this, cx| {
                        this.saving = false;
                        this.saved(text, stamp, cx);
                    });
                    return;
                }
                Ok(theirs) => {
                    let expect = Expect::shown(&theirs);
                    let diff = cx.background_spawn(async move {
                        let theirs = theirs.map(|(_, theirs)| theirs).unwrap_or_default();
                        compare(&theirs, &mine)
                    });
                    Ok((expect, diff.await))
                }
                Err(error) => Err(error),
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match shown {
                    Ok((expect, diff)) => this.ask_conflict(expect, diff, window, cx),
                    Err(error) => {
                        this.close_when_saved = false;
                        let text = t!(
                            "Не сохранено: {error}. Правки остались в редакторе.",
                            error = error
                        );
                        this.error = Some(text.into());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn ask_conflict(
        &mut self,
        expect: Expect,
        diff: Diff,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let this = cx.entity().downgrade();
        let (a, b, c) = (this.clone(), this.clone(), this);
        let choices = vec![
            Choice::new("cancel", t!("Отмена"), Look::Plain, move |_, cx| {
                let _ = a.update(cx, |this, _| this.close_when_saved = false);
            }),
            Choice::new(
                "reload",
                t!("Перечитать"),
                Look::Plain,
                move |window, cx| {
                    let _ = b.update(cx, |this, cx| {
                        this.close_when_saved = false;
                        this.reload(window, cx)
                    });
                },
            ),
            Choice::new(
                "overwrite",
                t!("Перезаписать"),
                Look::Danger,
                move |window, cx| {
                    let _ = c.update(cx, |this, cx| this.write(expect, false, window, cx));
                },
            ),
        ];
        let name = file_name(&self.path);
        Question::new(t!("«{name}» изменён на сервере", name = name), choices)
            .text(vec![
                t!("После открытия файл на сервере {} изменился: его сохранили из другого редактора либо изменил или удалил кто-то другой.", self.server)
                .into(),
                t!("«Перечитать» отбросит твои правки. Ниже видно, что изменится на сервере, если \
                 перезаписать его ими.")
                    .into(),
            ])
            .diff(diff)
            .escape(0)
            .open(window, cx);
    }

    fn ask_in_place(&mut self, expect: Expect, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity().downgrade();
        let (a, b) = (this.clone(), this);
        let choices = vec![
            Choice::new("cancel", t!("Отмена"), Look::Plain, move |_, cx| {
                let _ = a.update(cx, |this, _| this.close_when_saved = false);
            }),
            Choice::new(
                "in-place",
                t!("Записать напрямую"),
                Look::Danger,
                move |window, cx| {
                    let _ = b.update(cx, |this, cx| this.write(expect, true, window, cx));
                },
            ),
        ];
        let name = file_name(&self.path);
        Question::new(t!("Записать прямо в файл?"), choices)
            .text(vec![
                t!("«{name}» нельзя заменить безопасно: рядом не создать временный файл или не сохранить владельца.", name = name)
                .into(),
                t!("Если связь оборвётся во время записи, файл на сервере останется неполным.").into(),
            ])
            .escape(0)
            .open(window, cx);
    }

    /// Closes now, or asks what to do with unsaved changes first.
    pub fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dirty {
            cx.emit(EditorEvent::Close);
            return;
        }
        let this = cx.entity().downgrade();
        let (a, b) = (this.clone(), this);
        let choices = vec![
            Choice::cancel(),
            Choice::new(
                "discard",
                t!("Не сохранять"),
                Look::Danger,
                move |_, cx| {
                    let _ = a.update(cx, |_, cx| cx.emit(EditorEvent::Close));
                },
            ),
            Choice::new(
                "save",
                t!("Сохранить"),
                Look::Primary,
                move |window, cx| {
                    let _ = b.update(cx, |this, cx| {
                        this.close_when_saved = true;
                        this.save(window, cx);
                    });
                },
            ),
        ];
        let name = file_name(&self.path);
        Question::new(t!("Сохранить «{name}»?", name = name), choices)
            .text(vec![
                t!("Есть несохранённые изменения. Без сохранения они пропадут.").into(),
            ])
            .open(window, cx);
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let name: SharedString = file_name(&self.path).to_string().into();
        let path: SharedString = self.path.clone().into();
        let tip = path.clone();
        h_flex()
            .flex_none()
            .h(px(38.))
            .w_full()
            .pl(px(12.))
            .pr(px(6.))
            .gap_2()
            .whitespace_nowrap()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .id("editor-title")
                    .flex_shrink(1.)
                    .min_w_0()
                    .gap_1()
                    .test_support()
                    .aria_label(name.clone())
                    .child(div().min_w_0().truncate().child(name))
                    .when(self.dirty, |this| {
                        this.child(
                            div()
                                .id("editor-dot")
                                .flex_none()
                                .size(px(8.))
                                .rounded_full()
                                .bg(cx.theme().progress_bar)
                                .test_support(),
                        )
                    }),
            )
            .child(
                div()
                    .id("editor-path")
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis_start()
                    .text_size(px(12.))
                    .text_color(cx.theme().muted_foreground)
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(path),
            )
            .when(self.production, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(cx.theme().danger)
                        .child(t!("Боевой сервер")),
                )
            })
            .child(
                Button::new("editor-save")
                    .small()
                    .flex_none()
                    .icon(Icon::new(IconName::Save))
                    .label(if self.saving {
                        t!("Сохраняется…")
                    } else {
                        t!("Сохранить")
                    })
                    .disabled(self.saving || !self.dirty)
                    .tooltip(primary_label!("", "S", ""))
                    .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
            )
            .child(
                Button::new("editor-close")
                    .ghost()
                    .small()
                    .flex_none()
                    .icon(Icon::new(IconName::X))
                    .tooltip(t!("Закрыть ({})", primary_label!("", "W", "")))
                    .on_click(cx.listener(|this, _, window, cx| this.request_close(window, cx))),
            )
    }

    /// A centred explanation instead of the text.
    fn message(&self, title: String, detail: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let retry = matches!(self.status, EditorStatus::Failed(_));
        let download = matches!(self.status, EditorStatus::NotText | EditorStatus::TooLarge);
        v_flex()
            .id("editor-message")
            .size_full()
            .items_center()
            .justify_center()
            .gap_3()
            .px_6()
            .text_center()
            .test_support()
            .child(div().w_full().child(title))
            .when(!detail.is_empty(), |this| {
                this.child(
                    div()
                        .w_full()
                        .text_color(cx.theme().muted_foreground)
                        .child(detail),
                )
            })
            .when(download, |this| {
                this.child(
                    Button::new("editor-download")
                        .label(t!("Скачать…"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            cx.emit(EditorEvent::Download {
                                path: this.path.clone(),
                            })
                        })),
                )
            })
            .when(retry, |this| {
                this.child(
                    Button::new("editor-retry")
                        .label(t!("Повторить"))
                        .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
                )
            })
            .into_any_element()
    }
}

impl Render for RemoteEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.header(cx).into_any_element();
        let body = match (&self.status, &self.document) {
            (EditorStatus::Ready, Some(document)) => Editor::new(&document.input)
                .h(relative(1.))
                .bordered(false)
                .appearance(false)
                .into_any_element(),
            (EditorStatus::NotText, _) => {
                let title = match self.not_text {
                    NotText::Binary => t!("Это двоичный файл"),
                    NotText::NotUtf8 => t!("Файл не в кодировке UTF-8"),
                };
                let detail = t!("Открытие как текста испортило бы его при сохранении.");
                self.message(title.into(), detail, cx)
            }
            (EditorStatus::TooLarge, _) => {
                let limit = paths::size_text(EDITOR_LIMIT);
                let title = t!("Файл больше {limit}", limit = limit);
                self.message(
                    title,
                    t!("Его можно скачать и открыть на этом компьютере."),
                    cx,
                )
            }
            (EditorStatus::Failed(error), _) => {
                let title = match error {
                    SshError::PermissionDenied(_) => {
                        t!("Нет прав на чтение этого файла").to_string()
                    }
                    other => other.to_string(),
                };
                self.message(title, "", cx)
            }
            _ => self.message(t!("Загрузка…").into(), "", cx),
        };
        let footer = self.document.as_ref().map(|document| {
            let format = document.format;
            let encoding = if format.bom {
                t!("UTF-8 с BOM")
            } else {
                "UTF-8"
            };
            h_flex()
                .flex_none()
                .h(px(26.))
                .px_3()
                .gap_4()
                .whitespace_nowrap()
                .overflow_hidden()
                .border_t_1()
                .border_color(cx.theme().border)
                .text_size(px(12.))
                .text_color(cx.theme().muted_foreground)
                .child(self.server.clone())
                .child(div().flex_1())
                .child(t!("Переводы строк: {}", format.ending.label()))
                .child(encoding)
        });
        v_flex()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SaveFile, window, cx| this.save(window, cx)))
            .on_action(
                cx.listener(|this, _: &CloseFile, window, cx| this.request_close(window, cx)),
            )
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_size(px(13.))
            .child(header)
            .children(self.error.clone().map(|error| {
                div()
                    .id("editor-error")
                    .flex_none()
                    .w_full()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_color(cx.theme().danger)
                    .test_support()
                    .aria_label(error.clone())
                    .child(error)
            }))
            .child(div().flex_1().min_h_0().child(body))
            .children(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::{indentation, language_for};

    #[test]
    fn languages_and_indentation() {
        assert_eq!(language_for("app.ts"), "ts");
        assert_eq!(language_for(".env.local"), "bash");
        assert_eq!(language_for("Dockerfile"), "dockerfile");
        assert_eq!(language_for("LICENSE"), "text");
        let spaces = indentation("a\n  b\n    c\n");
        assert_eq!((spaces.tab_size, spaces.hard_tabs), (2, false));
        assert!(indentation("a:\n\tb\n\tc\n").hard_tabs);
        assert_eq!(indentation("plain\n").tab_size, 4);
    }
}
