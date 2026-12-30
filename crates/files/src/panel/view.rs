//! How the panel looks: header, tree, states and transfer lines.

use super::code::{CodeStatus, Session};
use super::*;
use crate::icons::icon_path;
use crate::transfers::Job;
use crate::tree::Row;
use gpui_kit::{
    assets::IconName,
    component::{
        Disableable as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Escape, Input},
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::ops::Range;

pub(super) const ROW: f32 = 24.;
const GUIDE: f32 = 12.;
/// The columns beside the name.
const DATE: f32 = 98.;
const SIZE: f32 = 84.;
/// From this width on both of them fit.
const WIDE: f32 = 380.;
/// Folders at the end of a long path that are named.
const SHOWN_STEPS: usize = 3;
/// A letter of the path, the slash and padding of a part, and what of the
/// panel's width the path does not get.
const LETTER: f32 = 7.6;
const BETWEEN: f32 = 14.;
const AROUND_PATH: f32 = 62.;
/// Letters of a shortened part that still say something.
const SHORTEST: usize = 4;

pub(super) fn delete_body(
    server: &str,
    production: bool,
    total: &str,
    inside: &str,
    cx: &App,
) -> AnyElement {
    v_flex()
        .gap_2()
        .child(div().text_color(cx.theme().muted_foreground).child(t!(
            "Удаление с сервера {server}. Восстановить не получится.{inside}",
            server = server,
            inside = inside
        )))
        .child(total.to_string())
        .when(production, |this| {
            this.child(
                h_flex()
                    .id("files-production-warning")
                    .test_support()
                    .gap_2()
                    .text_color(cx.theme().danger)
                    .child(Icon::new(IconName::TriangleAlert).flex_none())
                    .child(t!("Это боевой сервер.")),
            )
        })
        .into_any_element()
}

/// Indent guides, one per level.
fn guides(depth: usize, cx: &App) -> impl Iterator<Item = Div> {
    let color = cx.theme().border;
    (0..depth).map(move |_| {
        div()
            .flex_none()
            .w(px(GUIDE))
            .h(px(ROW))
            .border_r_1()
            .border_color(color)
    })
}

fn chevron(open: Option<bool>, cx: &App) -> Div {
    h_flex()
        .flex_none()
        .w(px(18.))
        .justify_center()
        .text_color(cx.theme().muted_foreground)
        .children(open.map(|open| {
            let icon = match open {
                true => IconName::ChevronDown,
                false => IconName::ChevronRight,
            };
            Icon::new(icon).size(px(13.))
        }))
}

fn file_image(path: String) -> Img {
    img(SharedString::from(path))
        .flex_none()
        .size(px(16.))
        .mr(px(6.))
}

/// A row's frame: fixed height, never wrapping.
fn line(depth: usize, cx: &App) -> Div {
    h_flex()
        .relative()
        .w_full()
        .h(px(ROW))
        .pl(px(6.))
        .pr(px(12.))
        .whitespace_nowrap()
        .overflow_hidden()
        .children(guides(depth, cx))
}

fn note(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

struct Dragged {
    source: Entity<FilesPanel>,
    path: String,
}
struct FromServer(Dragged);
struct FromComputer(Dragged);
struct Preview(String, Point<Pixels>);

impl Dragged {
    fn preview(&self, offset: Point<Pixels>, cx: &mut App) -> Entity<Preview> {
        let items = self.source.read(cx).drag_items(&self.path);
        let names = items.iter().map(|e| e.name.as_str()).collect::<Vec<_>>();
        cx.new(|_| Preview(crate::transfers::label_for(&names).to_string(), offset))
    }
}
impl Render for Preview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .left(self.1.x + px(10.))
            .top(self.1.y + px(8.))
            .px_2()
            .py_1()
            .rounded(cx.theme().radius)
            .bg(cx.theme().popover)
            .text_color(cx.theme().foreground)
            .text_size(px(13.))
            .max_w(px(260.))
            .truncate()
            .child(self.0.clone())
    }
}

impl FilesPanel {
    fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let wide = self.wide;
        let button = |id: &'static str, icon: IconName, tip: &'static str| {
            Button::new(id)
                .ghost()
                .small()
                .flex_none()
                // Ten buttons must fit the narrowest panel.
                .when(!wide, |button| button.w(px(22.)))
                .icon(Icon::new(icon))
                .tooltip(tip)
                .accessibility_label(tip)
        };
        let hidden = self.tree.show_hidden();
        let root = self.tree.root();
        let buttons = h_flex()
            .h(px(34.))
            .pl(px(6.))
            .pr(px(6.))
            .gap(px(if self.wide { 2. } else { 0. }))
            .child(
                button("files-back", IconName::ArrowLeft, t!("Назад"))
                    .disabled(self.visited.is_empty())
                    .on_click(cx.listener(|this, _, _, cx| this.go_back(cx))),
            )
            .child(
                button("files-parent", IconName::ArrowUp, t!("На папку выше"))
                    .disabled(root.is_empty() || root == "/")
                    .on_click(cx.listener(|this, _, _, cx| this.go_up(cx))),
            )
            .child(
                button("files-home", IconName::House, t!("Домашняя папка"))
                    .disabled(root.is_empty() || root == self.home)
                    .on_click(cx.listener(|this, _, _, cx| this.go_home(cx))),
            )
            .children(self.local.then(|| {
                div()
                    .relative()
                    .flex_none()
                    .child(
                        button("files-drives", IconName::HardDrive, t!("Диски")).on_click(
                            cx.listener(|this, _, window, cx| this.show_drives(window, cx)),
                        ),
                    )
                    .children(self.drive_menu.as_ref().map(|(menu, _)| {
                        deferred(
                            anchored()
                                .offset(point(px(0.), px(4.)))
                                .snap_to_window_with_margin(px(8.))
                                .child(menu.clone()),
                        )
                        .with_priority(1)
                    }))
            }))
            .child(div().flex_1())
            .children((!self.local && self.peer.is_none()).then(|| {
                let label = if cfg!(target_os = "macos") {
                    t!("Показать файлы этого Mac")
                } else {
                    t!("Показать файлы этого компьютера")
                };
                button("files-computer", IconName::Monitor, label)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FilesEvent::ShowComputer)))
            }))
            .when(!self.local, |buttons| {
                buttons.child(
                    button("files-upload", IconName::Upload, t!("Загрузить файлы"))
                        .on_click(cx.listener(|this, _, window, cx| this.pick_upload(window, cx))),
                )
            })
            .child(
                button("files-new-file", IconName::FilePlus, t!("Новый файл"))
                    .disabled(self.local && cfg!(windows) && self.tree.target_dir() == "/")
                    .on_click(cx.listener(|this, _, window, cx| this.start_new(false, window, cx))),
            )
            .child(
                button("files-new-folder", IconName::FolderPlus, t!("Новая папка"))
                    .disabled(self.local && cfg!(windows) && self.tree.target_dir() == "/")
                    .on_click(cx.listener(|this, _, window, cx| this.start_new(true, window, cx))),
            )
            .child(
                button(
                    "files-hidden",
                    if hidden {
                        IconName::Eye
                    } else {
                        IconName::EyeOff
                    },
                    if hidden {
                        t!("Не показывать скрытые файлы")
                    } else {
                        t!("Показывать скрытые файлы")
                    },
                )
                .selected(hidden)
                .on_click(cx.listener(|this, _, _, cx| {
                    let show = !this.tree.show_hidden();
                    this.tree.set_show_hidden(show);
                    if cfg!(windows) && this.local {
                        this.refresh(cx);
                    }
                    cx.notify();
                })),
            )
            .child(
                button("files-refresh", IconName::RefreshCw, t!("Обновить"))
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            )
            .child(
                button("files-collapse", IconName::CopyMinus, t!("Свернуть всё")).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.tree.collapse_all();
                        cx.notify();
                    }),
                ),
            );
        v_flex()
            .flex_none()
            .w_full()
            .border_b_1()
            .border_color(cx.theme().border)
            .when(self.peer.is_some(), |header| {
                let label = if self.local {
                    if cfg!(target_os = "macos") {
                        t!("Этот Mac")
                    } else {
                        t!("Этот компьютер")
                    }
                } else {
                    t!("Сервер")
                };
                header.child(
                    h_flex()
                        .h(px(32.))
                        .px_3()
                        .gap_2()
                        .child(
                            Icon::new(if self.local {
                                IconName::Monitor
                            } else {
                                IconName::Server
                            })
                            .small(),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(if self.local {
                                    label.to_owned()
                                } else {
                                    format!("{label} · {}", self.server)
                                }),
                        )
                        .children(self.production.then(|| {
                            div()
                                .flex_none()
                                .text_color(cx.theme().danger)
                                .child(t!("Боевой"))
                        })),
                )
            })
            .child(buttons)
            .child(self.path_line(cx))
            .into_any_element()
    }

    /// Whether the date and the size are shown. A narrow panel has room for one,
    /// and shows what it is sorted by.
    fn columns(&self) -> (bool, bool) {
        let by_date = self.tree.sort().by == SortBy::Modified;
        (self.wide || by_date, self.wide || !by_date)
    }

    /// The names of the columns; a click sorts.
    fn column_line(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let sort = self.tree.sort();
        let title = |id: &'static str, name: &'static str, by: SortBy| {
            let order = match (by, sort.descending) {
                _ if sort.by != by => "",
                (SortBy::Name, false) => t!(", от А до Я"),
                (SortBy::Name, true) => t!(", от Я до А"),
                (SortBy::Modified, false) => t!(", сначала старые"),
                (SortBy::Modified, true) => t!(", сначала новые"),
                (SortBy::Size, false) => t!(", сначала маленькие"),
                (SortBy::Size, true) => t!(", сначала большие"),
            };
            let arrow = match sort.descending {
                true => IconName::ArrowDown,
                false => IconName::ArrowUp,
            };
            h_flex()
                .id(id)
                .test_support()
                .role(Role::Button)
                .aria_label(SharedString::from(format!("{name}{order}")))
                .h_full()
                .gap(px(3.))
                .cursor_pointer()
                .hover(|this| this.text_color(theme.foreground))
                .on_click(cx.listener(move |this, _, _, cx| this.sort_by(by, cx)))
                .child(name)
                .when(sort.by == by, |this| {
                    this.text_color(theme.foreground)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(Icon::new(arrow).size(px(11.)).text_color(theme.primary))
                })
        };
        let (date, size) = self.columns();
        h_flex()
            .flex_none()
            .w_full()
            .h(px(26.))
            // Over the icons of the first level.
            .pl(px(24.))
            .pr(px(12.))
            .border_b_1()
            .border_color(theme.border)
            .text_size(px(12.))
            .text_color(theme.muted_foreground)
            .whitespace_nowrap()
            .child(
                title("files-sort-name", t!("Имя"), SortBy::Name)
                    .flex_1()
                    .min_w_0(),
            )
            .children(date.then(|| {
                title("files-sort-date", t!("Изменён"), SortBy::Modified)
                    .flex_none()
                    .w(px(DATE))
                    .justify_end()
            }))
            .children(size.then(|| {
                title("files-sort-size", t!("Размер"), SortBy::Size)
                    .flex_none()
                    .w(px(SIZE))
                    .justify_end()
            }))
            .into_any_element()
    }

    /// The path in parts: a click on one opens that folder, a click beside
    /// them or on the last lets the person type.
    fn path_line(&self, cx: &mut Context<Self>) -> AnyElement {
        let line = h_flex().h(px(28.)).w_full().px(px(6.)).pb(px(4.));
        if let Some(edit) = &self.path_edit {
            return line
                .child(
                    div()
                        .id("files-path-input")
                        .flex_1()
                        .min_w_0()
                        .on_action(cx.listener(|this, _: &Escape, window, cx| {
                            this.path_edit = None;
                            window.focus(&this.focus, cx);
                            cx.notify();
                        }))
                        .child(Input::new(&edit.input).xsmall()),
                )
                .into_any_element();
        }
        let theme = cx.theme();
        let root: SharedString = self.tree.root().to_string().into();
        let mut steps = match root.is_empty() {
            true => Vec::new(),
            false => paths::trail(&root),
        };
        // Of a long path the start and the end are shown; the dots open the
        // last folder left out.
        if steps.len() > SHOWN_STEPS + 2 {
            let last_hidden = steps.len() - SHOWN_STEPS - 1;
            let (path, _) = steps[last_hidden].clone();
            steps.splice(1..=last_hidden, [(path, "…".to_string())]);
        }
        // A narrow line folds more of the middle, so that the name of the open
        // folder stays whole. Letters of the mono font are of one width.
        let room = self.width - AROUND_PATH;
        let long = |steps: &[(String, String)]| {
            // The open folder is whole, the others may give way to a few letters.
            let text: usize = steps
                .iter()
                .enumerate()
                .map(|(at, (_, name))| match at + 1 == steps.len() {
                    true => name.chars().count(),
                    false => name.chars().count().min(SHORTEST),
                })
                .sum();
            self.width > 0. && text as f32 * LETTER + steps.len() as f32 * BETWEEN > room
        };
        while steps.len() > 2 && long(&steps) {
            if steps[1].1 != "…" {
                steps[1].1 = "…".into();
            } else if steps.len() > 3 {
                steps.remove(1);
                steps[1].1 = "…".into();
            } else {
                break;
            }
        }
        let last = steps.len().saturating_sub(1);
        let mut parts: Vec<AnyElement> = Vec::new();
        for (at, (path, name)) in steps.into_iter().enumerate() {
            if at > 1 {
                let slash = div()
                    .flex_none()
                    .text_color(theme.muted_foreground)
                    .child("/");
                parts.push(slash.into_any_element());
            }
            let part = div()
                .id(SharedString::from(format!("files-step-{at}")))
                .test_support()
                .role(Role::Button)
                .aria_label(SharedString::from(path.clone()))
                .px(px(3.))
                .rounded(px(4.))
                .whitespace_nowrap();
            // Short ends stay whole, long names in between give way.
            let part = match at == 0 || name == "…" {
                true => part.flex_none(),
                false => part.min_w(px(20.)).truncate(),
            };
            parts.push(match at == last {
                true => part.child(name).into_any_element(),
                false => part
                    .text_color(theme.muted_foreground)
                    .cursor_pointer()
                    .hover(|part| part.bg(theme.list_hover).text_color(theme.foreground))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.visit(path.clone(), cx);
                    }))
                    .child(name)
                    .into_any_element(),
            });
        }
        let [star, list] = self.favorite_buttons(cx);
        let theme = cx.theme();
        line.child(
            h_flex()
                .id("files-path")
                .flex_1()
                .min_w_0()
                .h_full()
                .overflow_hidden()
                .font_family(theme.mono_font_family.clone())
                .text_size(px(12.5))
                .cursor_text()
                .test_support()
                .role(Role::Label)
                .aria_label(root.clone())
                .tooltip(move |window, cx| {
                    Tooltip::new(t!("{root}\nЩёлкни рядом, чтобы ввести путь", root = root))
                        .build(window, cx)
                })
                .on_click(cx.listener(|this, _, window, cx| this.start_path_edit(window, cx)))
                .children(parts),
        )
        .child(star)
        .child(list)
        .into_any_element()
    }

    fn rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let focused = self.focus.is_focused(window);
        let rows: Vec<Row> = self.tree.rows().get(range).unwrap_or_default().to_vec();
        rows.iter().map(|row| self.row(row, focused, cx)).collect()
    }

    fn name_input(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let edit = self.edit.as_ref()?;
        Some(
            div()
                .id("files-name-input")
                .flex_1()
                .min_w_0()
                .on_action(cx.listener(|this, _: &Escape, window, cx| {
                    this.finish_edit(false, window, cx);
                    window.focus(&this.focus, cx);
                }))
                .child(
                    Input::new(&edit.input)
                        .xsmall()
                        .h(px(20.))
                        .px(px(4.))
                        .text_size(px(13.)),
                )
                .into_any_element(),
        )
    }

    fn row(&mut self, row: &Row, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let depth = row.depth;
        let dir: String = match row.entry() {
            Some(entry) if entry.opens_as_dir() => entry.path.clone(),
            Some(entry) => parent(&entry.path).to_string(),
            None => row.path.to_string(),
        };
        let content = match &row.kind {
            RowKind::Entry { entry, open } => {
                return self.entry_row(depth, entry.clone(), *open, dir, focused, cx);
            }
            RowKind::New { folder } => {
                let icon = icon_path("", *folder, false);
                line(depth, cx)
                    .child(chevron(None, cx))
                    .child(file_image(icon))
                    .children(self.name_input(cx))
            }
            RowKind::Loading => line(depth, cx)
                .child(chevron(None, cx))
                .child(note(t!("Загрузка…"), cx)),
            RowKind::Empty => line(depth, cx)
                .child(chevron(None, cx))
                .child(note(t!("Пусто"), cx)),
            RowKind::Error(error) => {
                let text = match error {
                    SshError::PermissionDenied(_) => t!("Нет прав на чтение").to_string(),
                    other => other.to_string(),
                };
                line(depth, cx)
                    .child(chevron(None, cx))
                    .child(note(text, cx).text_color(cx.theme().danger))
                    .children(self.local.then(|| {
                        let dir = dir.clone();
                        Button::new(SharedString::from(format!("retry-{dir}")))
                            .small()
                            .ghost()
                            .label(t!("Повторить"))
                            .on_click(cx.listener(move |this, _, _, cx| this.load(dir.clone(), cx)))
                    }))
            }
        };
        let id = SharedString::from(format!("note:{}", row.path));
        self.drop_target(content.id(id).test_support(), dir, cx)
            .into_any_element()
    }

    fn drop_target<E: InteractiveElement>(
        &self,
        element: E,
        dir: String,
        cx: &mut Context<Self>,
    ) -> E {
        if self.local {
            return element
                .drag_over::<FromServer>(|style, _, _, cx| style.bg(cx.theme().drop_target))
                .on_drop(cx.listener(move |this, drag: &FromServer, window, cx| {
                    cx.stop_propagation();
                    if let Some(peer) = this.peer.as_ref().and_then(WeakEntity::upgrade)
                        && peer == drag.0.source
                    {
                        peer.update(cx, |server, cx| {
                            let items = server.drag_items(&drag.0.path);
                            server.download_selection(items, dir.clone(), window, cx);
                        });
                    }
                }));
        }
        let target = dir.clone();
        element
            .drag_over::<FromComputer>(|style, _, _, cx| style.bg(cx.theme().drop_target))
            .on_drop(cx.listener(move |this, drag: &FromComputer, window, cx| {
                cx.stop_propagation();
                if let Some(peer) = this.peer.as_ref().and_then(WeakEntity::upgrade)
                    && peer == drag.0.source
                {
                    let items = peer.read(cx).drag_items(&drag.0.path);
                    this.send_selection(items, target.clone(), window, cx);
                }
            }))
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().drop_target))
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                cx.stop_propagation();
                this.upload_paths(paths.paths().to_vec(), dir.clone(), window, cx);
            }))
    }

    fn drag_items(&self, path: &str) -> Vec<Rc<FileEntry>> {
        if self.tree.is_selected(path) {
            self.tree.selected_roots()
        } else {
            self.tree.entry(path).cloned().into_iter().collect()
        }
    }

    fn transfer_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(peer) = self.peer.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        let items = self.tree.selected_roots();
        let target = peer.read(cx).root().to_owned();
        if self.local {
            peer.update(cx, |server, cx| {
                server.send_selection(items, target, window, cx)
            });
        } else {
            self.download_selection(items, target, window, cx);
        }
    }

    fn send_selection(
        &mut self,
        items: Vec<Rc<FileEntry>>,
        target: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = items
            .iter()
            .filter(|e| matches!(e.kind, FileKind::Dir | FileKind::File))
            .map(|e| local::native(&e.path))
            .collect();
        self.upload_paths(paths, target, window, cx);
    }

    fn entry_row(
        &mut self,
        depth: usize,
        entry: Rc<FileEntry>,
        open: bool,
        dir: String,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = entry.path.clone();
        let is_dir = entry.opens_as_dir();
        let selected = self.tree.is_selected(&path);
        let cursor = focused && self.tree.cursor().is_some_and(|c| c.path == path);
        let renaming = matches!(
            &self.edit,
            Some(Edit { naming: Naming::Rename { path: p }, .. }) if *p == path
        );
        let size = match entry.kind {
            FileKind::File => paths::size_text(entry.size),
            FileKind::Symlink => "↗".into(),
            _ => String::new(),
        };
        let (show_date, show_size) = self.columns();
        let date = match entry.modified {
            Some(time) if show_date => paths::when_text(time, &jiff::ZonedDateTime::now()),
            _ => String::new(),
        };
        let dim = cx.theme().muted_foreground;
        let cell = move |width: f32, text: String| {
            div()
                .flex_none()
                .w(px(width))
                .text_right()
                .text_size(px(12.))
                .text_color(dim)
                .child(text)
        };
        let hover = cx.theme().list_hover;
        let row = line(depth, cx)
            .id(SharedString::from(format!("row:{path}")))
            .test_support()
            .aria_label(entry.name.clone())
            .aria_selected(selected)
            .map(|this| match selected {
                true => this.bg(cx.theme().list_active),
                false => this.hover(move |s| s.bg(hover)),
            })
            .child(chevron(is_dir.then_some(open), cx))
            .child(file_image(icon_path(&entry.name, is_dir, open)))
            .map(|this| match renaming {
                true => this.children(self.name_input(cx)),
                false => this
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(entry.name.clone()),
                    )
                    .children(show_date.then(|| cell(DATE, date)))
                    .children(show_size.then(|| cell(SIZE, size))),
            })
            .when(cursor && !renaming, |this| {
                this.child(
                    div()
                        .absolute()
                        .inset_0()
                        .border_1()
                        .border_color(cx.theme().ring),
                )
            });
        let row = match renaming {
            true => row,
            false => {
                let row = if self.peer.is_some() {
                    let drag = Dragged {
                        source: cx.entity(),
                        path: path.clone(),
                    };
                    if self.local {
                        row.on_drag(FromComputer(drag), |d, offset, _, cx| {
                            d.0.preview(offset, cx)
                        })
                    } else {
                        row.on_drag(FromServer(drag), |d, offset, _, cx| d.0.preview(offset, cx))
                    }
                } else {
                    row
                };
                let (click, menu) = (path.clone(), path);
                row.on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.click(&click, event, window, cx)
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _, window, cx| {
                        window.focus(&this.focus, cx);
                        this.pressed_row = true;
                        if !this.tree.is_selected(&menu) {
                            this.tree.select_only(&menu);
                        }
                        cx.notify();
                    }),
                )
            }
        };
        self.drop_target(row, dir, cx).into_any_element()
    }

    /// What covers the tree when the folder at the top has nothing to list.
    fn root_state(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = v_flex()
            .size_full()
            .items_center()
            .gap_3()
            .pt(px(48.))
            .px_4()
            .text_center()
            .text_color(cx.theme().muted_foreground);
        let state = match self.tree.root_state() {
            Root::Shown => return None,
            // A new item is being named in an otherwise empty folder.
            _ if !self.tree.rows().is_empty() => return None,
            Root::Loading => state.id("files-loading").child(t!("Загрузка…")),
            Root::Empty => state
                .id("files-empty")
                .child(
                    div()
                        .text_color(cx.theme().foreground)
                        .child(t!("Папка пуста")),
                )
                .child(if self.local {
                    t!("Перетащите сюда файлы с сервера")
                } else if cfg!(target_os = "macos") {
                    t!("Перетащите сюда файлы из Finder")
                } else {
                    t!("Перетащите сюда файлы из Проводника")
                }),
            Root::Failed => {
                let error = self.tree.error(self.tree.root());
                let text = match error {
                    Some(SshError::PermissionDenied(_)) => {
                        t!("Нет прав на чтение этой папки").into()
                    }
                    // A missing folder on a drive that is there is `NotFound`.
                    Some(SshError::Local(_))
                        if self.local && drives::on_volume(self.tree.root()) =>
                    {
                        t!("Диск или папка недоступны. Проверь подключение диска.").into()
                    }
                    Some(SshError::NotFound(_)) => t!("Такой папки нет").into(),
                    Some(other) => other.to_string(),
                    None => String::new(),
                };
                state
                    .id("files-error")
                    .aria_label(text.clone())
                    .child(div().w_full().text_color(cx.theme().foreground).child(text))
                    // Without a connection the banner above offers the only way on.
                    .children(self.disconnected.is_none().then(|| {
                        h_flex()
                            .flex_wrap()
                            .justify_center()
                            .gap_2()
                            .child(
                                Button::new("files-up")
                                    .small()
                                    .label(t!("На уровень выше"))
                                    .on_click(cx.listener(|this, _, _, cx| this.go_up(cx))),
                            )
                            .child(
                                Button::new("files-retry")
                                    .small()
                                    .label(t!("Повторить"))
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                            )
                    }))
            }
        };
        Some(state.test_support().into_any_element())
    }

    fn tree_area(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.tree.rows().len();
        let body = match self.root_state(cx) {
            Some(state) => state,
            None => div()
                .size_full()
                .py(px(4.))
                .child(
                    uniform_list(
                        "files-rows",
                        count,
                        cx.processor(|this, range, window, cx| this.rows(range, window, cx)),
                    )
                    .size_full()
                    .track_scroll(&self.scroll),
                )
                .vertical_scrollbar(&self.scroll)
                .into_any_element(),
        };
        let root = self.tree.root().to_string();
        let area = div()
            .id("files-tree")
            .size_full()
            .when(self.edit.is_none(), |this| this.key_context(CONTEXT))
            .test_support()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event, _, cx| this.type_ahead(event, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus, cx);
                    // A row below the pointer has already taken the press.
                    if !std::mem::take(&mut this.pressed_row) {
                        this.tree.clear_selection();
                        cx.notify();
                    }
                }),
            )
            .when(self.local, |area| {
                area.on_action(
                    cx.listener(|this, _: &ShowDrives, window, cx| this.show_drives(window, cx)),
                )
            })
            .on_action(cx.listener(|this, _: &SelectUp, _, cx| this.step(-1, false, cx)))
            .on_action(cx.listener(|this, _: &SelectDown, _, cx| this.step(1, false, cx)))
            .on_action(cx.listener(|this, _: &ExtendUp, _, cx| this.step(-1, true, cx)))
            .on_action(cx.listener(|this, _: &ExtendDown, _, cx| this.step(1, true, cx)))
            .on_action(
                cx.listener(|this, _: &SelectFirst, _, cx| this.step(isize::MIN / 2, false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectLast, _, cx| this.step(isize::MAX / 2, false, cx)),
            )
            .on_action(cx.listener(|this, _: &PageUp, _, cx| this.step(-this.page(), false, cx)))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| this.step(this.page(), false, cx)))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| {
                this.tree.select_all();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CollapseOrParent, _, cx| {
                this.tree.left();
                this.reveal_cursor(cx);
            }))
            .on_action(cx.listener(|this, _: &ExpandOrChild, _, cx| {
                if let Some(dir) = this.tree.right() {
                    this.load(dir, cx);
                }
                this.reveal_cursor(cx);
            }))
            .on_action(cx.listener(|this, _: &GoUp, _, cx| this.go_up(cx)))
            .on_action(cx.listener(|this, _: &GoBack, _, cx| this.go_back(cx)))
            .on_action(cx.listener(|this, _: &GoHome, _, cx| this.go_home(cx)))
            .on_action(cx.listener(|this, _: &EnterFolder, _, cx| this.enter_folder(cx)))
            .on_action(cx.listener(|this, _: &Open, _, cx| this.open_cursor(cx)))
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| this.copy_path(cx)))
            .on_action(cx.listener(|this, _: &AddFavorite, _, cx| this.mark_selected(true, cx)))
            .on_action(cx.listener(|this, _: &RemoveFavorite, _, cx| this.mark_selected(false, cx)))
            .on_action(cx.listener(|this, _: &TransferSelection, window, cx| {
                this.transfer_selection(window, cx)
            }))
            .on_action(cx.listener(|this, _: &SwitchSide, window, cx| {
                if let Some(peer) = this.peer.as_ref().and_then(WeakEntity::upgrade) {
                    window.focus(&peer.focus_handle(cx), cx);
                } else {
                    cx.propagate();
                }
            }))
            .when(self.local, |area| {
                area.on_action(cx.listener(|this, _: &Reveal, _, cx| this.reveal(cx)))
                    .when(cfg!(target_os = "macos"), |area| {
                        area.on_action(cx.listener(|this, _: &Permissions, window, cx| {
                            this.show_rights(window, cx)
                        }))
                    })
            })
            .when(!self.local, |area| {
                area.on_action(
                    cx.listener(|this, _: &ShowVersions, window, cx| {
                        this.show_versions(window, cx)
                    }),
                )
                .on_action(
                    cx.listener(|this, _: &OpenInEditor, window, cx| this.open_in_code(window, cx)),
                )
                .on_action(
                    cx.listener(|_, _: &ChooseEditor, _, cx| cx.emit(FilesEvent::ChooseEditor)),
                )
                .on_action(cx.listener(|this, _: &FollowLog, _, cx| this.follow_cursor(cx)))
                .on_action(
                    cx.listener(|this, _: &Download, window, cx| this.pick_download(window, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &UploadHere, window, cx| this.pick_upload(window, cx)),
                )
                .on_action(cx.listener(|this, _: &OpenInTerminal, _, cx| this.open_in_terminal(cx)))
                .on_action(
                    cx.listener(|this, _: &Permissions, window, cx| this.show_rights(window, cx)),
                )
            })
            .on_action(
                cx.listener(|this, _: &NewFile, window, cx| this.start_new(false, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &NewFolder, window, cx| this.start_new(true, window, cx)),
            )
            .on_action(cx.listener(|this, _: &Delete, window, cx| this.confirm_delete(window, cx)))
            .on_action(cx.listener(|this, _: &Rename, window, cx| this.start_rename(window, cx)))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.refresh(cx)))
            .child(body);
        let this = cx.entity().downgrade();
        self.drop_target(area, root, cx)
            .context_menu(move |menu, _, cx| match this.upgrade() {
                Some(this) => this.read(cx).menu(menu),
                None => menu,
            })
    }

    /// The right-click menu for what is selected.
    fn menu(&self, menu: PopupMenu) -> PopupMenu {
        let selected = self.tree.selected();
        let menu = menu.action_context(self.focus.clone()).min_w(px(228.));
        if self.local {
            let reveal = if cfg!(target_os = "macos") {
                t!("Показать в Finder")
            } else {
                t!("Показать в Проводнике")
            };
            return menu
                .when(!selected.is_empty(), |m| {
                    m.menu(t!("Отправить на сервер"), Box::new(TransferSelection))
                        .separator()
                })
                .when(selected.len() == 1 && selected[0].opens_as_dir(), |m| {
                    m.menu(t!("Перейти в папку"), Box::new(EnterFolder))
                })
                .map(|m| self.favorite_item(m))
                .menu(reveal, Box::new(Reveal))
                .menu(t!("Скопировать путь"), Box::new(CopyPath))
                .separator()
                .menu_with_disabled(
                    t!("Новый файл"),
                    Box::new(NewFile),
                    cfg!(windows) && self.tree.target_dir() == "/",
                )
                .menu_with_disabled(
                    t!("Новая папка"),
                    Box::new(NewFolder),
                    cfg!(windows) && self.tree.target_dir() == "/",
                )
                .when(!selected.is_empty(), |m| {
                    m.separator()
                        .menu_with_disabled(
                            t!("Переименовать"),
                            Box::new(Rename),
                            selected.len() != 1
                                || mutations::protected(&selected[0].path, &self.home),
                        )
                        .when(cfg!(target_os = "macos"), |m| {
                            m.menu_with_disabled(
                                t!("Права доступа…"),
                                Box::new(Permissions),
                                selected.len() != 1,
                            )
                        })
                })
                .separator()
                .menu(t!("Обновить"), Box::new(Refresh))
                .when(!selected.is_empty(), |menu| {
                    menu.item(
                        PopupMenuItem::new(t!("Удалить…"))
                            .action(Box::new(Delete))
                            .disabled(
                                selected
                                    .iter()
                                    .any(|e| mutations::protected(&e.path, &self.home)),
                            )
                            .danger(),
                    )
                });
        }
        let offline = self.disconnected.is_some();
        if offline {
            return self
                .favorite_item(menu)
                .menu(t!("Скопировать путь"), Box::new(CopyPath));
        }
        if selected.is_empty() {
            return menu
                .menu(t!("Загрузить сюда…"), Box::new(UploadHere))
                .menu(t!("Новый файл"), Box::new(NewFile))
                .menu(t!("Новая папка"), Box::new(NewFolder))
                .separator()
                .menu(t!("Открыть в терминале"), Box::new(OpenInTerminal))
                .menu(t!("Скопировать путь"), Box::new(CopyPath))
                .menu(t!("Обновить"), Box::new(Refresh));
        }
        let many = selected.len() > 1;
        let folder = self.tree.cursor().is_some_and(|c| c.opens_as_dir());
        let open_in = match &self.external {
            Some(editor) => t!("Открыть в {}", editor.name),
            None => t!("Открыть в редакторе").to_string(),
        };
        menu.when(self.peer.is_some(), |m| {
            let label = if cfg!(target_os = "macos") {
                t!("Скачать на Mac")
            } else {
                t!("Скачать на этот компьютер")
            };
            m.menu(label, Box::new(TransferSelection)).separator()
        })
        .menu(t!("Открыть"), Box::new(Open))
        .when(folder && !many, |menu| {
            menu.menu(t!("Перейти в папку"), Box::new(EnterFolder))
        })
        .map(|menu| self.favorite_item(menu))
        .menu_with_disabled(open_in, Box::new(OpenInEditor), folder || many)
        .menu(t!("Другой редактор…"), Box::new(ChooseEditor))
        .menu_with_disabled(t!("Следить за логом"), Box::new(FollowLog), folder || many)
        .when(self.versions.is_some(), |menu| {
            menu.menu_with_disabled(
                t!("Прежние версии…"),
                Box::new(ShowVersions),
                folder || many,
            )
        })
        .menu(t!("Скачать…"), Box::new(Download))
        .menu(t!("Загрузить сюда…"), Box::new(UploadHere))
        .separator()
        .menu(t!("Новый файл"), Box::new(NewFile))
        .menu(t!("Новая папка"), Box::new(NewFolder))
        .separator()
        .menu(t!("Открыть в терминале"), Box::new(OpenInTerminal))
        .menu(t!("Скопировать путь"), Box::new(CopyPath))
        .separator()
        .menu_with_disabled(t!("Переименовать"), Box::new(Rename), many)
        .menu_with_disabled(t!("Права доступа…"), Box::new(Permissions), many)
        .when(self.peer.is_some(), |m| {
            m.menu(t!("Обновить"), Box::new(Refresh))
        })
        .item(
            PopupMenuItem::new(t!("Удалить…"))
                .action(Box::new(Delete))
                .danger(),
        )
    }

    fn lost_banner(&self, reason: &SharedString, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .id("files-lost")
            .flex_none()
            .gap_2()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_color(cx.theme().danger)
            .test_support()
            .child(Icon::new(IconName::Unplug).flex_none())
            .child(
                div()
                    .id("files-lost-text")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .tooltip({
                        let reason = reason.clone();
                        move |window, cx| Tooltip::new(reason.clone()).build(window, cx)
                    })
                    .child(t!("Нет связи")),
            )
            .child(
                Button::new("files-reconnect")
                    .small()
                    .flex_none()
                    .label(t!("Повторить"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FilesEvent::Reconnect))),
            )
    }

    /// One line at the bottom: an icon, a name, a short status and a cross.
    fn status_line(
        &self,
        icon: IconName,
        name: SharedString,
        status: String,
        cross: (SharedString, &'static str),
        on_cross: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex()
            .w_full()
            .gap_2()
            .whitespace_nowrap()
            .child(
                Icon::new(icon)
                    .flex_none()
                    .size(px(14.))
                    .text_color(cx.theme().muted_foreground),
            )
            .child(div().flex_1().min_w_0().truncate().child(name))
            .child(
                div()
                    .flex_none()
                    .text_color(cx.theme().muted_foreground)
                    .child(status),
            )
            .child(
                Button::new(cross.0)
                    .ghost()
                    .xsmall()
                    .flex_none()
                    .icon(Icon::new(IconName::X))
                    .tooltip(cross.1)
                    .on_click(cx.listener(move |this, _, window, cx| on_cross(this, window, cx))),
            )
    }

    fn job_line(&self, job: &Job, cx: &mut Context<Self>) -> AnyElement {
        let info = &job.info;
        let id = job.id;
        let icon = match info.kind {
            TransferKind::Upload => IconName::Upload,
            TransferKind::Download => IconName::Download,
            TransferKind::Delete => IconName::X,
            TransferKind::Other => IconName::TriangleAlert,
        };
        let status = match &info.state {
            TransferState::Running if info.kind == TransferKind::Delete => {
                t!("{} из {}", info.done, info.total)
            }
            TransferState::Running if info.total == 0 => "…".into(),
            TransferState::Running => format!("{}%", job.percent()),
            TransferState::Done => match info.kind {
                TransferKind::Delete => t!("удалено").into(),
                _ => t!("готово").into(),
            },
            TransferState::Cancelled => t!("отменено").into(),
            TransferState::Failed(_) => t!("ошибка").into(),
            TransferState::NeedsInPlace => t!("ждёт").into(),
        };
        let running = info.state == TransferState::Running;
        let tip = if running {
            t!("Отменить")
        } else {
            t!("Убрать")
        };
        let cross = (SharedString::from(format!("files-job-x-{id}")), tip);
        let line = self.status_line(
            icon,
            info.name.clone(),
            status,
            cross,
            move |this, _, cx| this.dismiss(id, cx),
            cx,
        );
        let ratio = job.percent() as f32 / 100.;
        v_flex()
            .id(("files-job", id))
            .w_full()
            .gap_1()
            .test_support()
            .child(line)
            .when(running, |this| {
                this.child(
                    div()
                        .w_full()
                        .h(px(4.))
                        .rounded(px(2.))
                        .bg(cx.theme().border)
                        .child(
                            div()
                                .h_full()
                                .w(relative(ratio))
                                .rounded(px(2.))
                                .bg(cx.theme().progress_bar),
                        ),
                )
            })
            .map(|this| match &info.state {
                TransferState::Failed(message) => this.child(problem(id, message, cx)),
                TransferState::NeedsInPlace => this.child(
                    h_flex().child(
                        Button::new(("files-in-place", id))
                            .xsmall()
                            .label(t!("Записать напрямую…"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.ask_in_place(id, window, cx)
                            })),
                    ),
                ),
                _ => this,
            })
            .into_any_element()
    }

    /// A file open in an external editor: what became of it on the left, what
    /// can be done on the right.
    fn code_line(&self, session: &Session, cx: &mut Context<Self>) -> AnyElement {
        let id = session.id;
        let editor = &session.editor.name;
        let theme = cx.theme();
        let (muted, warning, danger) = (theme.muted_foreground, theme.warning, theme.danger);
        let (status, color) = match &session.status {
            CodeStatus::Watching => (t!("открыт"), muted),
            CodeStatus::Changed => (t!("изменён"), warning),
            CodeStatus::Sending => (t!("отправка…"), muted),
            CodeStatus::Sent => (t!("отправлен"), muted),
            CodeStatus::Asking => (t!("ждёт ответа"), warning),
            CodeStatus::Failed(_) => (t!("не отправлен"), danger),
        };
        // The line has no room for the editor: it is told on hover.
        let about = SharedString::from(t!("{} в {}: {}", session.remote, editor, status));
        let send = |label: &'static str, cx: &mut Context<Self>| {
            Button::new(SharedString::from(format!("files-code-send-{id}")))
                .small()
                .primary()
                .flex_none()
                .icon(Icon::new(IconName::Upload))
                .tooltip(t!("{} на сервер {} из {}", label, self.server, editor))
                .accessibility_label(label)
                .on_click(cx.listener(move |this, _, window, cx| this.review(id, window, cx)))
        };
        let action = match &session.status {
            CodeStatus::Changed => Some(send(t!("Отправить"), cx)),
            CodeStatus::Failed(_) => Some(send(t!("Отправить ещё раз"), cx)),
            CodeStatus::Sent if self.versions.is_some() => {
                let path = session.remote.clone();
                Some(
                    Button::new(SharedString::from(format!("files-code-versions-{id}")))
                        .ghost()
                        .small()
                        .flex_none()
                        .icon(Icon::new(IconName::RotateCcwClock))
                        .tooltip(t!("Прежние версии"))
                        .accessibility_label(t!("Прежние версии"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.versions_of(path.clone(), window, cx)
                        })),
                )
            }
            _ => None,
        };
        let line = h_flex()
            .w_full()
            .gap_2()
            .whitespace_nowrap()
            .child(
                file_image(icon_path(file_name(&session.remote), false, false))
                    .flex_none()
                    .size(px(16.)),
            )
            .child(
                h_flex()
                    .id(SharedString::from(format!("files-code-name-{id}")))
                    .flex_1()
                    .min_w_0()
                    .items_baseline()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(file_name(&session.remote).to_string()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(color)
                            .child(status),
                    )
                    .tooltip(move |window, cx| Tooltip::new(about.clone()).build(window, cx)),
            )
            .children(action)
            .child(
                Button::new(SharedString::from(format!("files-code-x-{id}")))
                    .ghost()
                    .small()
                    .flex_none()
                    .icon(Icon::new(IconName::X))
                    .tooltip(t!("Прекратить следить"))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.close_code(id, window, cx)),
                    ),
            );
        v_flex()
            .id(("files-code", id))
            .w_full()
            .gap_1()
            .test_support()
            .child(line)
            .when_some(
                match &session.status {
                    CodeStatus::Failed(message) => Some(message),
                    _ => None,
                },
                |this, message| this.child(problem(id, message, cx)),
            )
            .into_any_element()
    }

    fn bottom(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if self.jobs.is_empty() && self.codes.is_empty() {
            return None;
        }
        let codes: Vec<AnyElement> = self.codes.iter().map(|s| self.code_line(s, cx)).collect();
        let jobs: Vec<AnyElement> = self.jobs.iter().map(|j| self.job_line(j, cx)).collect();
        Some(
            v_flex()
                .id("files-transfers")
                .flex_none()
                .max_h(px(190.))
                .overflow_y_scroll()
                .gap_2()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .test_support()
                .children(codes)
                .children(jobs),
        )
    }
}

/// An error under a transfer line: up to three lines, in full on hover.
fn problem(id: u64, message: &str, cx: &App) -> impl IntoElement + use<> {
    let message = SharedString::from(message.to_string());
    let tip = message.clone();
    div()
        .id(("files-problem", id))
        .w_full()
        .line_clamp(3)
        .text_size(px(12.))
        .text_color(cx.theme().danger)
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(message)
}

impl Render for FilesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.header(cx).into_any_element();
        let lost = self
            .disconnected
            .clone()
            .map(|reason| self.lost_banner(&reason, cx).into_any_element());
        let offline = lost.is_some();
        let tree = self.tree_area(cx).into_any_element();
        let bottom = self.bottom(cx).map(IntoElement::into_any_element);
        let columns = self.column_line(cx);
        let favorites = self.favorites_overlay(cx);
        let (this, width) = (cx.weak_entity(), self.width);
        let measure = canvas(
            move |bounds, window, cx| {
                let now = f32::from(bounds.size.width);
                if now != width {
                    window.defer(cx, move |_, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.width = now;
                            this.wide = now >= WIDE;
                            cx.notify();
                        });
                    });
                }
            },
            |_, _, _, _| {},
        );
        v_flex()
            .relative()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_size(px(13.))
            .child(measure.absolute().inset_0())
            .child(header)
            .children(lost)
            // The list of favorites lies over what is under the header.
            .child(
                v_flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(columns)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .when(offline, |this| this.opacity(0.55))
                            .child(tree),
                    )
                    .children(bottom)
                    .children(favorites),
            )
    }
}
