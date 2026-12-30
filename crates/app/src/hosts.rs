//! The host list: search, groups, rows or cards.

use crate::{
    app::{
        Boxfish, DeleteSelected, HOSTS_CONTEXT, OpenSelected, SelectLeft, SelectNext,
        SelectPrevious, SelectRight, TEXT_SIZE, View,
    },
    hotkeys::hint,
    widgets::{
        empty_state, environment_label, environment_name, key_hint, last_used, logo, os_badge,
    },
};
use boxfish_agents::{cut_name, name_width, names_tip, one_line};
use boxfish_core::{
    model::{Host, HostId, new_id, parse_target},
    secrets::{self, Secret},
    ssh_config, store,
    text::io_text,
};
use boxfish_tools::host_removal_note;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        dialog::DialogButtonProps,
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, PopupMenuItem},
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::path::Path;

const DETAILS_MIN: f32 = 260.;
const DETAILS_MAX: f32 = 600.;
/// What the host list keeps when its neighbour is dragged wide.
const LIST_MIN: f32 = 412.;
/// What the address keeps in a row whose name takes its room.
const LEAST_ADDRESS: f32 = 72.;

/// The width the host settings get beside a list, out of `room` for both.
fn details_width(wanted: f32, room: f32) -> f32 {
    wanted.min(room - LIST_MIN).clamp(DETAILS_MIN, DETAILS_MAX)
}

/// The edge of the host settings while it is dragged.
struct DetailsEdge;

impl Render for DetailsEdge {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl Boxfish {
    pub fn watch_search(
        search: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        vec![cx.subscribe_in(
            search,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let shown = this.shown_ids(cx);
                    if !this.selected.as_ref().is_some_and(|id| shown.contains(id)) {
                        this.select(shown.first().cloned(), window, cx);
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.open_selected(window, cx),
                _ => {}
            },
        )]
    }

    fn query(&self, cx: &App) -> SharedString {
        self.search.read(cx).value()
    }

    /// Hosts in the order they are drawn.
    pub fn shown_ids(&self, cx: &App) -> Vec<HostId> {
        let Some(store) = &self.store else {
            return Vec::new();
        };
        store
            .grouped(&self.query(cx))
            .into_iter()
            .flat_map(|(_, hosts)| hosts.into_iter().map(|host| host.id.clone()))
            .collect()
    }

    fn move_selection(&mut self, by: isize, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.shown_ids(cx);
        if ids.is_empty() {
            return;
        }
        let at = self
            .selected
            .as_ref()
            .and_then(|id| ids.iter().position(|other| other == id));
        let next = match at {
            Some(at) => at.saturating_add_signed(by).min(ids.len() - 1),
            None => 0,
        };
        self.select(Some(ids[next].clone()), window, cx);
        self.reveal = true;
    }

    /// Enter and a double click connect; a host without an address asks for
    /// one first.
    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.selected_host() {
            Some(host) if host.address.trim().is_empty() => self.form.focus_address(window, cx),
            Some(host) => {
                let id = host.id.clone();
                self.connect_to(&id, window, cx);
            }
            None => {}
        }
    }

    pub fn add_host(&mut self, host: Host, window: &mut Window, cx: &mut Context<Self>) {
        let Some(store) = &mut self.store else {
            return;
        };
        let id = host.id.clone();
        let needs_address = host.address.is_empty();
        store.hosts.push(host);
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.hosts_edited(cx);
        self.select(Some(id), window, cx);
        self.reveal = true;
        if needs_address {
            self.form.focus_address(window, cx);
        }
    }

    fn new_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut host = Host::new(t!("Новый хост"), "");
        host.group = self
            .selected_host()
            .map(|h| h.group.clone())
            .unwrap_or_default();
        self.add_host(host, window, cx);
    }

    fn duplicate_host(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut copy) = self.store.as_ref().and_then(|s| s.host(id)).cloned() else {
            return;
        };
        copy.id = new_id();
        copy.name = t!("{} (копия)", copy.name);
        copy.last_used = None;
        for snippet in &mut copy.snippets {
            snippet.id = new_id();
        }
        self.add_host(copy, window, cx);
    }

    fn import_ssh_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let (Some(path), Some(home)) = (ssh_config::default_path(), std::env::home_dir()) {
            self.import_ssh_file(&path, &home, window, cx);
        }
    }

    pub fn import_ssh_file(
        &mut self,
        path: &Path,
        home: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = match std::fs::read(path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                window.push_notification(
                    t!("Файла {} нет, брать хосты неоткуда.", path.display()),
                    cx,
                );
                return;
            }
            Err(error) => {
                self.problem = Some(
                    t!(
                        "Не удалось прочитать {}: {}",
                        path.display(),
                        io_text(&error)
                    )
                    .into(),
                );
                return cx.notify();
            }
        };
        let hosts = ssh_config::parse(&text, home);
        let Some(store) = &mut self.store else {
            return;
        };
        let added = store.add_new_hosts(hosts);
        self.tell_agents(cx);
        self.sync_tools(cx);
        let Some(added) = self.report(added, cx) else {
            return;
        };
        let message = match added {
            0 => t!("Новых хостов в ~/.ssh/config нет.").to_string(),
            n => t!("Добавлено хостов: {n}.", n = n),
        };
        window.push_notification(message, cx);
        if self.selected.is_none() {
            let first = self.shown_ids(cx).first().cloned();
            self.select(first, window, cx);
        }
        cx.notify();
    }

    fn ask_delete(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.store.as_ref().and_then(|store| store.host(id)) else {
            return;
        };
        let title = SharedString::from(t!("Удалить «{}»?", host.name));
        let id = host.id.clone();
        let mut text =
            t!("Настройки, сниппеты и пароль хоста удалятся. Сам сервер не изменится.").to_string();
        if let Some(store) = &self.store
            && let Some(note) = host_removal_note(store, &id)
        {
            text = format!("{text} {note}");
        }
        let this = cx.entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (this, id) = (this.clone(), id.clone());
            dialog
                .title(title.clone())
                .description(text.clone())
                .button_props(
                    DialogButtonProps::default()
                        .show_cancel(true)
                        .cancel_text(t!("Отмена"))
                        .ok_text(t!("Удалить"))
                        .ok_variant(ButtonVariant::Danger),
                )
                .on_ok(move |_, window, cx| {
                    this.update(cx, |this, cx| this.delete_host(&id, window, cx));
                    true
                })
        });
    }

    pub(crate) fn delete_host(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let ids = self.shown_ids(cx);
        let at = ids.iter().position(|other| other == id).unwrap_or(0);
        let next = ids
            .get(at + 1)
            .or_else(|| at.checked_sub(1).and_then(|at| ids.get(at)))
            .cloned();
        if let Some(store) = &mut self.store {
            let removed = store.remove_host(id);
            self.report(removed, cx);
        }
        // Off in tests, which must not touch the real Credential Manager.
        if let Some(store) = self.connect_env.secrets.clone() {
            let id = id.to_string();
            cx.spawn(async move |this, cx| {
                let deleted = secrets::aside(&store, move |store, _| {
                    let password = store.delete(&id, Secret::Password);
                    store.delete(&id, Secret::Passphrase).and(password)
                });
                let deleted = deleted.await;
                this.update(cx, |this, cx| this.report(deleted, cx)).ok();
            })
            .detach();
        }
        self.hosts_edited(cx);
        self.select(next, window, cx);
        self.list_focus.focus(window, cx);
    }

    fn toolbar(&self, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let cards = self.store.as_ref().is_some_and(|s| s.settings.host_cards);
        let layout = |id: &'static str, icon: IconName, label: &'static str, value: bool| {
            let on = cards == value;
            h_flex()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .aria_selected(on)
                .w(px(30.))
                .h_full()
                .justify_center()
                .rounded(px(5.))
                .text_color(if on {
                    theme.foreground
                } else {
                    theme.muted_foreground
                })
                .when(on, |this| this.bg(theme.accent))
                .hover(|this| this.text_color(theme.foreground))
                .child(Icon::new(icon).size(px(16.)))
                .tooltip(move |window, cx| {
                    component::tooltip::Tooltip::new(label).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(store) = &mut this.store {
                        store.settings.host_cards = value;
                        let result = store.save_settings();
                        this.report(result, cx);
                    }
                    this.reveal = true;
                    cx.notify();
                }))
                .test_support()
        };
        let hint = (width >= 480. && self.query(cx).is_empty())
            .then(|| hint("find_host", false, cx))
            .flatten();
        h_flex()
            .flex_none()
            .gap_2()
            .px_4()
            .py_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        let by = match event.keystroke.key.as_str() {
                            "down" => 1,
                            "up" => -1,
                            "escape" => {
                                this.list_focus.focus(window, cx);
                                return cx.stop_propagation();
                            }
                            _ => return,
                        };
                        this.move_selection(by, window, cx);
                        cx.stop_propagation();
                    }))
                    .child(
                        Input::new(&self.search)
                            .id("search")
                            .aria_label(t!("Найти хост"))
                            .cleanable(true)
                            .prefix(
                                Icon::new(IconName::Search)
                                    .size(px(16.))
                                    .text_color(theme.muted_foreground),
                            )
                            .when_some(hint, |this, keys| this.suffix(key_hint(keys, cx))),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .h(px(32.))
                    .p(px(2.))
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.sidebar)
                    .child(layout("as-rows", IconName::Rows3, t!("Строки"), false))
                    .child(layout(
                        "as-cards",
                        IconName::LayoutGrid,
                        t!("Карточки"),
                        true,
                    )),
            )
            .child(
                Button::new("import-hosts")
                    .icon(IconName::FileInput)
                    .tooltip(t!("Взять хосты из ~/.ssh/config"))
                    .accessibility_label(t!("Взять хосты из ~/.ssh/config"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.import_ssh_config(window, cx)),
                    ),
            )
            .child(
                Button::new("add-host")
                    .icon(IconName::Plus)
                    .label(t!("Добавить"))
                    .on_click(cx.listener(|this, _, window, cx| this.new_host(window, cx))),
            )
    }

    /// What rows and cards share: selection, double click and the menu.
    fn host_item(&self, host: &Host, item: Stateful<Div>, cx: &mut Context<Self>) -> AnyElement {
        let id = host.id.clone();
        let menu_id = host.id.clone();
        let target = host.target();
        let this = cx.entity();
        item.test_support()
            .role(Role::ListBoxOption)
            .aria_label(host.name.clone())
            .aria_selected(self.selected.as_ref() == Some(&host.id))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener({
                    let id = id.clone();
                    move |this, _, window, cx| this.select(Some(id.clone()), window, cx)
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.list_focus.focus(window, cx);
                this.select(Some(id.clone()), window, cx);
                if event.click_count() == 2 {
                    this.open_selected(window, cx);
                }
            }))
            .context_menu(move |menu, _, _| {
                let on = |f: fn(&mut Boxfish, &str, &mut Window, &mut Context<Boxfish>)| {
                    let (this, id) = (this.clone(), menu_id.clone());
                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        this.update(cx, |this, cx| f(this, &id, window, cx))
                    }
                };
                let target = target.clone();
                menu.item(
                    PopupMenuItem::new(t!("Копировать адрес")).on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(target.clone()))
                    }),
                )
                .item(PopupMenuItem::new(t!("Сделать копию")).on_click(on(
                    |this, id, window, cx| this.duplicate_host(id, window, cx),
                )))
                .separator()
                .item(
                    PopupMenuItem::new(t!("Удалить…"))
                        .danger()
                        .on_click(on(|this, id, window, cx| this.ask_delete(id, window, cx))),
                )
            })
            .into_any_element()
    }

    /// The name of a host in the list, with the whole of it in a tooltip.
    fn host_name(&self, host: &Host) -> impl IntoElement + use<> {
        let (cut, _layout) = cut_name(&host.name);
        #[cfg(test)]
        self.host_names
            .borrow_mut()
            .insert(host.id.clone(), _layout);
        let whole = vec![("host-tip-name", one_line(&host.name))];
        cut.id(SharedString::from(format!("name-of-{}", host.id)))
            .tooltip(names_tip(whole))
            .test_support()
    }

    fn host_row(
        &self,
        host: &Host,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let show_date = width > 560.;
        // A name that does not fit its share takes room from the address.
        // Margins, padding, the badge, the gaps and the date are not shared.
        let fixed = 32. + 24. + 24. + if show_date { 92. + 12. } else { 0. };
        let name = name_width(&host.name, FontWeight::NORMAL, TEXT_SIZE, window)
            + label_room(host, window);
        let least_name = name.min(px(width - fixed - LEAST_ADDRESS)).max(px(110.));
        let on = self.selected.as_ref() == Some(&host.id);
        let row = h_flex()
            .id(SharedString::from(format!("host-{}", host.id)))
            .flex_none()
            .h(px(40.))
            .mx_2()
            .px_2()
            .gap_3()
            .rounded(theme.radius)
            .map(|this| {
                if on {
                    this.bg(theme.list_active)
                } else {
                    this.hover(|this| this.bg(theme.list_hover))
                }
            })
            .child(os_badge(host.os.as_ref(), 24., cx))
            .child(
                grow(h_flex(), 1.1)
                    .min_w(least_name)
                    .gap_2()
                    .child(self.host_name(host))
                    .children(environment_label(host, cx).map(|label| labelled(host, label))),
            )
            .child(
                grow(div(), 1.5)
                    .min_w_0()
                    .truncate()
                    .font_family(theme.mono_font_family.clone())
                    .text_size(px(13.))
                    .text_color(theme.muted_foreground)
                    .child(shown_target(host))
                    .id(SharedString::from(format!("address-of-{}", host.id)))
                    .test_support(),
            )
            .when(show_date, |this| {
                this.child(
                    div()
                        .flex_none()
                        .w(px(92.))
                        .truncate()
                        .text_right()
                        .text_size(px(13.))
                        .text_color(theme.muted_foreground)
                        .child(last_used(host.last_used)),
                )
            });
        self.host_item(host, row, cx)
    }

    fn host_card(
        &self,
        host: &Host,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        // Borders, padding, the badge and its gap leave this for the text.
        let room = px(width - 2. - 24. - 38. - 12.);
        let name = name_width(&host.name, FontWeight::NORMAL, TEXT_SIZE, window);
        // The label goes to the address when the name needs its line.
        let below = name + label_room(host, window) > room;
        let (above, below) = match environment_label(host, cx) {
            label if below => (None, label),
            label => (label, None),
        };
        let above = above.map(|label| labelled(host, label));
        let below = below.map(|label| labelled(host, label));
        let on = self.selected.as_ref() == Some(&host.id);
        let card = h_flex()
            .id(SharedString::from(format!("host-{}", host.id)))
            .w_full()
            .gap_3()
            .px_3()
            .py(px(11.))
            .rounded(px(9.))
            .border_1()
            .bg(theme.popover)
            .border_color(if on {
                theme.primary
            } else {
                transparent_black()
            })
            .when(!on, |this| {
                this.hover(|this| this.border_color(theme.border))
            })
            .child(os_badge(host.os.as_ref(), 38., cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .child(self.host_name(host))
                            .children(above),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_size(px(12.5))
                                    .line_height(px(20.))
                                    .text_color(theme.muted_foreground)
                                    .child(if host.address.is_empty() {
                                        t!("адрес не указан").to_string()
                                    } else {
                                        host.address.clone()
                                    }),
                            )
                            .children(below),
                    ),
            );
        self.host_item(host, card, cx)
    }

    /// The scrolled children, one per line of the list, and the line that
    /// holds the selected host.
    fn host_lines(
        &self,
        width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> (Vec<AnyElement>, Option<usize>) {
        let query = self.query(cx);
        let one = |element: AnyElement| (vec![element], None);
        let Some(store) = &self.store else {
            return one(empty_state(t!("Список хостов недоступен."), cx).into_any_element());
        };
        if store.hosts.is_empty() {
            let logo = logo(64., window, cx);
            return one(v_flex()
                .w_full()
                .items_center()
                .pt(px(40.))
                .child(div().id("empty-logo").test_support().child(logo))
                .child(
                    empty_state(t!("Хостов пока нет."), cx).pt_3().child(
                        h_flex()
                            .flex_wrap()
                            .justify_center()
                            .gap_2()
                            .child(
                                Button::new("add-first")
                                    .primary()
                                    .icon(IconName::Plus)
                                    .label(t!("Добавить хост"))
                                    .on_click(
                                        cx.listener(|this, _, window, cx| {
                                            this.new_host(window, cx)
                                        }),
                                    ),
                            )
                            .child(
                                Button::new("import-first")
                                    .icon(IconName::FileInput)
                                    .label(t!("Взять из ~/.ssh/config"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.import_ssh_config(window, cx)
                                    })),
                            ),
                    ),
                )
                .into_any_element());
        }
        let groups = store.grouped(&query);
        if groups.is_empty() {
            return one(empty_state(t!("Такого хоста нет в списке."), cx)
                .children(parse_target(&query).map(|host| {
                    Button::new("add-typed")
                        .icon(IconName::Plus)
                        .label(t!("Добавить {}", host.target()))
                        .max_w_full()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.add_host(host.clone(), window, cx)
                        }))
                }))
                .into_any_element());
        }
        let cards = store.settings.host_cards;
        let titled = groups.len() > 1 || !groups[0].0.is_empty();
        let columns = card_columns(width);
        // As `card_columns` counts: margins of 16 and gaps of 8.
        let card_width = (width - 32. - 8. * (columns - 1) as f32) / columns as f32;
        let mut lines = Vec::new();
        let mut selected_line = None;
        for (name, hosts) in groups {
            if titled {
                lines.push(
                    h_flex()
                        .flex_none()
                        .items_baseline()
                        .gap_2()
                        .px_4()
                        .pt_3()
                        .pb(px(5.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(match name {
                                    "" => t!("Без группы").to_string(),
                                    name => name.to_string(),
                                }),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(13.))
                                .text_color(cx.theme().muted_foreground)
                                .child(hosts.len().to_string()),
                        )
                        .into_any_element(),
                );
            }
            let is_selected = |host: &&Host| self.selected.as_ref() == Some(&host.id);
            if !cards {
                for host in hosts {
                    if is_selected(&host) {
                        selected_line = Some(lines.len());
                    }
                    lines.push(self.host_row(host, width, window, cx));
                }
                continue;
            }
            for line in hosts.chunks(columns) {
                if line.iter().any(is_selected) {
                    selected_line = Some(lines.len());
                }
                lines.push(
                    h_flex()
                        .flex_none()
                        .items_stretch()
                        .gap_2()
                        .px_4()
                        .pt(px(2.))
                        .pb(px(6.))
                        // Equal cells, also in a short last line.
                        .children((0..columns).map(|at| {
                            div().flex_1().min_w_0().children(
                                line.get(at)
                                    .map(|host| self.host_card(host, card_width, window, cx)),
                            )
                        }))
                        .into_any_element(),
                );
            }
        }
        lines.push(div().flex_none().h_3().into_any_element());
        (lines, selected_line)
    }

    pub fn hosts_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        debug_assert!(self.view == View::Hosts);
        let details = self.details_view(cx);
        let room = f32::from(window.viewport_size().width) - Self::nav_width(window);
        let wanted = self
            .store
            .as_ref()
            .map_or(store::DETAILS_WIDTH, |store| store.settings.details_width);
        let details_width = details_width(wanted.into(), room);
        let width = room - if details.is_some() { details_width } else { 0. };
        let (lines, selected_line) = self.host_lines(width, window, cx);
        if std::mem::take(&mut self.reveal)
            && let Some(line) = selected_line
        {
            self.list_scroll.scroll_to_item(line);
        }
        let cards = self.store.as_ref().is_some_and(|s| s.settings.host_cards);
        let columns = if cards {
            card_columns(width) as isize
        } else {
            1
        };
        h_flex()
            .flex_1()
            .min_w_0()
            .items_stretch()
            .on_drag_move(
                cx.listener(|this, event: &DragMoveEvent<DetailsEdge>, window, cx| {
                    let wanted = f32::from(event.bounds.right() - event.event.position.x);
                    this.resize_details(wanted, window, cx);
                }),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(self.toolbar(width, cx))
                    .child(
                        div()
                            .id("host-list")
                            .role(Role::ListBox)
                            .aria_label(t!("Хосты"))
                            .key_context(HOSTS_CONTEXT)
                            .test_support()
                            .track_focus(&self.list_focus)
                            .on_action(cx.listener(move |this, _: &SelectNext, window, cx| {
                                this.move_selection(columns, window, cx)
                            }))
                            .on_action(cx.listener(move |this, _: &SelectPrevious, window, cx| {
                                this.move_selection(-columns, window, cx)
                            }))
                            .on_action(cx.listener(|this, _: &SelectRight, window, cx| {
                                this.move_selection(1, window, cx)
                            }))
                            .on_action(cx.listener(|this, _: &SelectLeft, window, cx| {
                                this.move_selection(-1, window, cx)
                            }))
                            .on_action(cx.listener(|this, _: &OpenSelected, window, cx| {
                                this.open_selected(window, cx)
                            }))
                            .on_action(cx.listener(|this, _: &DeleteSelected, window, cx| {
                                if let Some(id) = this.selected.clone() {
                                    this.ask_delete(&id, window, cx)
                                }
                            }))
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                v_flex()
                                    .id("host-lines")
                                    .size_full()
                                    .track_scroll(&self.list_scroll)
                                    .overflow_y_scroll()
                                    .children(lines),
                            )
                            .vertical_scrollbar(&self.list_scroll),
                    ),
            )
            .children(details.map(|details| {
                div()
                    .id("host-details")
                    .test_support()
                    .relative()
                    .flex_none()
                    .w(px(details_width))
                    .border_l_1()
                    .border_color(cx.theme().border)
                    .child(details)
                    .child(
                        div()
                            .id("details-edge")
                            .test_support()
                            .absolute()
                            .left_0()
                            .top_0()
                            .w(px(5.))
                            .h_full()
                            .cursor_col_resize()
                            .hover(|this| this.bg(cx.theme().border))
                            .on_drag(DetailsEdge, |_, _, _, cx| cx.new(|_| DetailsEdge)),
                    )
            }))
    }

    fn resize_details(&mut self, wanted: f32, window: &Window, cx: &mut Context<Self>) {
        let room = f32::from(window.viewport_size().width) - Self::nav_width(window);
        let width = details_width(wanted, room).round() as u16;
        if let Some(store) = &mut self.store
            && store.settings.details_width != width
        {
            store.settings.details_width = width;
            self.settings_changed = true;
            self.flush_later(cx);
            cx.notify();
        }
    }
}

fn card_columns(width: f32) -> usize {
    (((width - 32. + 8.) / (180. + 8.)).floor() as usize).max(1)
}

/// The environment label under an id a test finds it by.
fn labelled(host: &Host, label: Div) -> impl IntoElement + use<> {
    label
        .id(SharedString::from(format!("label-of-{}", host.id)))
        .test_support()
}

/// What `environment_label` and its gap take beside a name.
fn label_room(host: &Host, window: &Window) -> Pixels {
    environment_name(host.environment).map_or(px(0.), |text| {
        name_width(text, FontWeight::NORMAL, px(12.), window) + px(8.)
    })
}

/// A flex item that takes `share` of the free width, whatever its content.
fn grow(mut item: Div, share: f32) -> Div {
    let style = item.style();
    style.flex_grow = Some(share);
    style.flex_shrink = Some(1.);
    style.flex_basis = Some(relative(0.).into());
    item
}

fn shown_target(host: &Host) -> String {
    if host.address.is_empty() {
        t!("адрес не указан").into()
    } else {
        host.target()
    }
}
