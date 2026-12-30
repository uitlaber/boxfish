//! Folders the person marked, to open them without typing the path: a star at
//! the end of the path line and a list with a search beside it. The list is
//! kept by the owner of the panel; see [`FilesEvent::Favorite`].
use super::*;
use boxfish_core::model::{folder_path, is_favorite};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Escape, Input, InputEvent, InputState},
        menu::PopupMenu,
        scroll::{Scrollbar, ScrollbarMode},
        tooltip::Tooltip,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::collections::BTreeSet;
use std::ops::Range;

/// A row of the list is one line.
const ROW_HEIGHT: f32 = 26.;
const PATH_SIZE: f32 = 11.5;
/// What of the panel's width a row does not give to its two texts: the margins
/// around the list, the paddings, the gaps and the cross.
const AROUND_TEXTS: f32 = 72.;

/// The list while it is open.
pub(super) struct Favorites {
    search: Entity<InputState>,
    /// Among the rows the search leaves.
    selected: usize,
    scroll: UniformListScrollHandle,
    _subscription: Subscription,
}

impl FilesPanel {
    /// The folders marked for this server or computer, in the order of adding.
    /// `None` when they cannot be kept.
    pub fn set_favorites(&mut self, favorites: Option<Vec<String>>, cx: &mut Context<Self>) {
        if self.favorites != favorites {
            self.favorites = favorites;
            // The open list stays; only its selection may now point past it.
            let last = self.shown_favorites(cx).len().saturating_sub(1);
            if let Some(list) = &mut self.favorites_list {
                list.selected = list.selected.min(last);
            }
            cx.notify();
        }
    }

    pub(super) fn is_favorite(&self, path: &str) -> bool {
        !path.is_empty()
            && self
                .favorites
                .as_ref()
                .is_some_and(|folders| is_favorite(folders, path))
    }

    fn mark(&mut self, path: &str, on: bool, cx: &mut Context<Self>) {
        if self.favorites.is_some() && !path.is_empty() {
            let path = folder_path(path).to_string();
            cx.emit(FilesEvent::Favorite { path, on });
        }
    }

    /// The one folder the right-click menu is about.
    fn selected_folder(&self) -> Option<String> {
        match self.tree.selected().as_slice() {
            [entry] if entry.opens_as_dir() => Some(entry.path.clone()),
            _ => None,
        }
    }

    pub(super) fn mark_selected(&mut self, on: bool, cx: &mut Context<Self>) {
        if let Some(path) = self.selected_folder() {
            self.mark(&path, on, cx);
        }
    }

    pub(super) fn favorite_item(&self, menu: PopupMenu) -> PopupMenu {
        match self.selected_folder().filter(|_| self.favorites.is_some()) {
            Some(path) if self.is_favorite(&path) => {
                menu.menu(t!("Убрать из избранного"), Box::new(RemoveFavorite))
            }
            Some(_) => menu.menu(t!("Добавить в избранное"), Box::new(AddFavorite)),
            None => menu,
        }
    }

    /// The marked folders the search leaves, in the order of adding.
    fn shown_favorites(&self, cx: &App) -> Vec<String> {
        let query = self
            .favorites_list
            .as_ref()
            .map_or_else(String::new, |list| {
                list.search.read(cx).value().trim().to_lowercase()
            });
        let folders = self.favorites.iter().flatten();
        folders
            // The name is a part of the path.
            .filter(|path| self.display_path(path).to_lowercase().contains(&query))
            .cloned()
            .collect()
    }

    fn open_favorites(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(SharedString::from(t!("Найти в избранном")))
        });
        search.update(cx, |search, cx| search.focus(window, cx));
        let subscription = cx.subscribe_in(
            &search,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    if let Some(list) = &mut this.favorites_list {
                        list.selected = 0;
                        list.scroll.scroll_to_item(0, ScrollStrategy::Top);
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } => {
                    let at = this.favorites_list.as_ref().map_or(0, |list| list.selected);
                    if let Some(path) = this.shown_favorites(cx).get(at) {
                        this.open_favorite(path.clone(), window, cx);
                    }
                }
                _ => {}
            },
        );
        self.favorites_list = Some(Favorites {
            search,
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            _subscription: subscription,
        });
        cx.notify();
    }

    /// Closes the list and gives the keyboard back to the files.
    fn close_favorites(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.favorites_list.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn open_favorite(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.close_favorites(window, cx);
        self.visit(path, cx);
    }

    fn step_favorite(&mut self, by: isize, cx: &mut Context<Self>) {
        let count = self.shown_favorites(cx).len();
        if let Some(list) = &mut self.favorites_list
            && count > 0
        {
            list.selected = list.selected.saturating_add_signed(by).min(count - 1);
            list.scroll
                .scroll_to_item(list.selected, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    /// The star of the open folder and the arrow of the list, at the end of the
    /// path line.
    pub(super) fn favorite_buttons(&self, cx: &mut Context<Self>) -> [AnyElement; 2] {
        let root = self.tree.root().to_string();
        let marked = self.is_favorite(&root);
        let tip = if marked {
            t!("Убрать эту папку из избранного")
        } else {
            t!("Добавить эту папку")
        };
        let icon = match marked {
            true => IconName::StarFill,
            false => IconName::Star,
        };
        let button = |id: &'static str, icon: IconName, tip: &'static str| {
            Button::new(id)
                .ghost()
                .xsmall()
                .flex_none()
                .w(px(22.))
                .icon(icon)
                .tooltip(tip)
                .accessibility_label(tip)
        };
        let star = button("files-favorite-star", icon, tip)
            .selected(marked)
            .disabled(root.is_empty() || self.favorites.is_none())
            .on_click(cx.listener(move |this, _, _, cx| this.mark(&root, !marked, cx)));
        let list = button(
            "files-favorites",
            IconName::ChevronDown,
            t!("Избранные папки"),
        )
        .selected(self.favorites_list.is_some())
        .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
            // The press that has just closed the list does not open it again.
            let closed = this.favorites_closed_by.take();
            let same = matches!(event, ClickEvent::Mouse(m) if Some(m.down.position) == closed);
            match this.favorites_list {
                Some(_) => this.close_favorites(window, cx),
                None if !same => this.open_favorites(window, cx),
                None => {}
            }
        }));
        [star.into_any_element(), list.into_any_element()]
    }

    /// The open list, laid over the files: it never covers the path line, and
    /// in a low window it gets lower and scrolls.
    pub(super) fn favorites_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let list = self.favorites_list.as_ref()?;
        let count = self.shown_favorites(cx).len();
        let theme = cx.theme();
        let note = |text: &'static str| {
            div()
                .id("files-favorites-note")
                .test_support()
                .aria_label(text)
                .px_2()
                .py_1()
                .text_color(theme.muted_foreground)
                .child(text)
                .into_any_element()
        };
        let body = match &self.favorites {
            None => note(t!("Сервера нет в списке: избранное негде хранить")),
            Some(folders) if folders.is_empty() => note(t!("Здесь будут избранные папки")),
            Some(_) if count == 0 => note(t!("Ничего не найдено")),
            Some(_) => div()
                .relative()
                .h(px(count as f32 * ROW_HEIGHT))
                .min_h_0()
                .child(
                    uniform_list(
                        "files-favorites-rows",
                        count,
                        cx.processor(|this, range, window, cx| {
                            this.favorite_rows(range, window, cx)
                        }),
                    )
                    .size_full()
                    // The bar stands beside the crosses.
                    .pr(px(8.))
                    .track_scroll(&list.scroll),
                )
                .child(
                    // Seen at once: it tells that there is more below.
                    div()
                        .absolute()
                        .inset_0()
                        .child(Scrollbar::vertical(&list.scroll).mode(ScrollbarMode::Always)),
                )
                .into_any_element(),
        };
        let popup = v_flex()
            .id("files-favorites-list")
            .test_support()
            .occlude()
            .min_h_0()
            .w_full()
            .p(px(4.))
            .gap(px(4.))
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .shadow_md()
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let by = match event.keystroke.key.as_str() {
                    "down" => 1,
                    "up" => -1,
                    _ => return,
                };
                this.step_favorite(by, cx);
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &Escape, window, cx| this.close_favorites(window, cx)))
            .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                this.favorites_closed_by = Some(event.position);
                // The keyboard goes back to the files; what was pressed takes
                // it from them afterwards if it wants it.
                let searching = this
                    .favorites_list
                    .as_ref()
                    .is_some_and(|list| list.search.focus_handle(cx).contains_focused(window, cx));
                if searching {
                    this.close_favorites(window, cx);
                } else {
                    this.favorites_list = None;
                    cx.notify();
                }
            }))
            .child(
                div().flex_none().child(
                    Input::new(&list.search)
                        .id("files-favorites-search")
                        .xsmall()
                        .prefix(
                            Icon::new(IconName::Search)
                                .size(px(12.))
                                .text_color(theme.muted_foreground),
                        ),
                ),
            )
            .child(body);
        Some(
            v_flex()
                .absolute()
                .inset_0()
                .p(px(3.))
                .child(popup)
                .into_any_element(),
        )
    }

    fn favorite_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let shown = self.shown_favorites(cx);
        let all = self.favorites.clone().unwrap_or_default();
        let selected = self.favorites_list.as_ref().map_or(0, |list| list.selected);
        range
            .filter_map(|at| Some((at, shown.get(at)?.clone())))
            .map(|(at, path)| self.favorite_row(at, path, &all, at == selected, window, cx))
            .collect()
    }

    /// The name, the folder it lies in, and a cross that takes the mark off
    /// without opening the folder, which may be gone.
    fn favorite_row(
        &self,
        at: usize,
        path: String,
        all: &[String],
        selected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = match file_name(&path) {
            "" => path.clone(),
            name => name.to_string(),
        };
        let font = window.text_style().font();
        let width = |text: &str, size: f32| {
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                color: black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let text = SharedString::from(text.to_string());
            let line = window
                .text_system()
                .shape_line(text, px(size), &[run], None);
            f32::from(line.width)
        };
        let texts = (self.width - AROUND_TEXTS).max(0.);
        let room = texts - width(&name, 13.).min(texts * 0.6);
        let windows = self.local && cfg!(windows);
        let place = place(&path, all, windows, |text| width(text, PATH_SIZE) <= room);
        let full = SharedString::from(self.display_path(&path));
        let tip = full.clone();
        let remove = t!("Убрать из избранного");
        let gone = path.clone();
        let theme = cx.theme();
        let folder = SharedString::from(format!("favorite:{path}"));
        let row =
            h_flex()
                .id(SharedString::from(format!("files-favorite-{at}")))
                .test_support()
                .role(Role::Button)
                .aria_label(full)
                .aria_selected(selected)
                .w_full()
                .h(px(ROW_HEIGHT))
                .pl_2()
                .pr(px(2.))
                .gap_2()
                .rounded(px(4.))
                .whitespace_nowrap()
                .cursor_pointer()
                .map(|row| match selected {
                    true => row.bg(theme.list_active),
                    false => row.hover(|row| row.bg(theme.list_hover)),
                })
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .child(
                    div()
                        .flex_none()
                        .max_w(px(texts * 0.6))
                        .truncate()
                        .child(name),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(PATH_SIZE))
                        .text_color(theme.muted_foreground)
                        .child(place),
                )
                .child(
                    Button::new(SharedString::from(format!("files-unfavorite-{at}")))
                        .ghost()
                        .xsmall()
                        .flex_none()
                        .icon(IconName::X)
                        .tooltip(remove)
                        .accessibility_label(remove)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            // Not a click on the row, which would open the folder.
                            cx.stop_propagation();
                            if let Some(list) = &this.favorites_list {
                                list.search
                                    .update(cx, |search, cx| search.focus(window, cx));
                            }
                            this.mark(&gone, false, cx);
                        })),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_favorite(path.clone(), window, cx)
                }));
        // Under an id of the folder, or the tooltip of a removed row would
        // stay over the one that took its place.
        div().id(folder).w_full().child(row).into_any_element()
    }
}

/// The folders above `path`, from the root down.
fn above(path: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    parts.pop();
    parts
}

/// The folder a favorite lies in, shortened by whole parts until it `fits`.
/// The parts that tell it from the others of the same name always stay.
fn place(path: &str, all: &[String], windows: bool, fits: impl Fn(&str) -> bool) -> String {
    // The root lies nowhere.
    if path == "/" {
        return String::new();
    }
    let parts = above(path);
    let mut others: Vec<Vec<&str>> = all
        .iter()
        .filter(|other| *other != path && file_name(other) == file_name(path))
        .map(|other| above(other))
        .collect();
    let mut kept = BTreeSet::new();
    while !others.is_empty() {
        // The part that leaves the fewest of them looking the same.
        let same = |at: usize| others.iter().filter(|o| o.get(at) == parts.get(at)).count();
        // Of equals the deepest: it usually says the most.
        let Some(best) = (0..parts.len()).rev().min_by_key(|at| same(*at)) else {
            break;
        };
        if same(best) == others.len() {
            break;
        }
        others.retain(|other| other.get(best) == parts.get(best));
        kept.insert(best);
    }
    let separator = if windows { "\\" } else { "/" };
    let text = |kept: &BTreeSet<usize>| {
        let mut out: Vec<&str> = Vec::new();
        for (at, part) in parts.iter().enumerate() {
            if kept.contains(&at) {
                out.push(part);
            } else if out.last() != Some(&"…") {
                out.push("…");
            }
        }
        let root = !windows && (kept.contains(&0) || parts.is_empty());
        match root {
            true => format!("/{}", out.join(separator)),
            false => out.join(separator),
        }
    };
    // Then as much of both ends as there is room for, the nearest part first.
    for step in 0..parts.len() {
        let at = match step % 2 {
            0 => parts.len() - 1 - step / 2,
            _ => step / 2,
        };
        let mut more = kept.clone();
        if more.insert(at) && fits(&text(&more)) {
            kept = more;
        }
    }
    text(&kept)
}

#[cfg(test)]
mod tests {
    use super::place;

    fn places(all: &[&str], room: usize) -> Vec<String> {
        let all: Vec<String> = all.iter().map(|path| path.to_string()).collect();
        all.iter()
            .map(|path| place(path, &all, false, |text| text.chars().count() <= room))
            .collect()
    }

    #[test]
    fn a_long_place_is_shortened_by_whole_parts() {
        let all = ["/srv/sites/customer-portal/releases/storage/logs"];
        assert_eq!(
            places(&all, 60),
            ["/srv/sites/customer-portal/releases/storage"]
        );
        assert_eq!(places(&all, 20), ["/srv/sites/…/storage"]);
        assert_eq!(places(&all, 16), ["/srv/…/storage"]);
        assert_eq!(places(&all, 1), ["…"]);
        assert_eq!(places(&["/var", "/"], 20), ["/", ""]);
    }

    #[test]
    fn equal_names_keep_what_tells_them_apart() {
        let all = [
            "/srv/portal/releases/2026-01/storage/logs",
            "/srv/portal/releases/2026-02/storage/logs",
            "/home/tester/shop/logs",
            "/home/tester/shop/old/logs",
        ];
        for room in [1, 12, 20, 80] {
            let found = places(&all, room);
            for (at, place) in found.iter().enumerate() {
                assert!(!found[..at].contains(place), "{room}: {found:?}");
            }
        }
        assert_eq!(places(&all, 1)[..2], ["…/2026-01/…", "…/2026-02/…"]);
    }
}
