//! The tabs in the title bar and the quick way to a host.

use crate::palette::{Found, Goal};
use crate::{
    app::{Boxfish, View},
    container::{Inside, Place},
    grid::Split,
    hotkeys::with_hint,
    look,
    session::{COMMAND_DONE, Phase, SessionTab, TabEvent, TabLook},
    settings::Section,
    widgets::{logo, os_badge},
};
use boxfish_agents::ActionNotices;
use boxfish_core::{
    model::set_favorite,
    model::{AuthMethod, Environment, Host, HostId, parse_target},
    ssh,
    store::{Cursor, RightClick, Settings},
};
use boxfish_mcp::TerminalSnapshot;
use boxfish_terminal::{CursorShape, TerminalOptions};
use boxfish_tools::{SnippetView, command_line};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        button::ButtonVariant,
        dialog::DialogButtonProps,
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::rc::Rc;

/// The quick host picker.
pub struct Switcher {
    pub input: Entity<InputState>,
    pub at: usize,
    scroll: ScrollHandle,
    /// The picked host opens beside the terminal on the screen.
    pub split: Option<Split>,
    _watch: Subscription,
}

/// A press on a control in the title bar must not start moving the window.
fn keep_press(event: &MouseDownEvent, window: &mut Window, cx: &mut App) {
    let _ = event;
    window.prevent_default();
    cx.stop_propagation();
}

/// The state of a session in a word and as a dot.
pub fn state_dot(phase: &Phase, cx: &App) -> (&'static str, Div) {
    let theme = cx.theme();
    let (state, dot) = match phase {
        Phase::Connecting => (
            t!("подключается"),
            div().border_2().border_color(theme.primary),
        ),
        Phase::Live => (t!("подключён"), div().bg(theme.success)),
        Phase::Failed(_) => (t!("ошибка"), div().bg(theme.danger)),
        Phase::Ended(_) => (
            t!("отключён"),
            div().border_1().border_color(theme.muted_foreground),
        ),
    };
    (state, dot.flex_none().size(px(8.)).rounded_full())
}

fn terminal_options(settings: &Settings) -> TerminalOptions {
    TerminalOptions {
        cursor: match settings.cursor {
            Cursor::Block | Cursor::Unknown => CursorShape::Block,
            Cursor::Beam => CursorShape::Beam,
            Cursor::Underline => CursorShape::Underline,
        },
        cursor_blink: settings.cursor_blink,
        scrollback: settings.scrollback as usize,
        copy_on_select: settings.copy_on_select,
        right_click_menu: settings.right_click == RightClick::Menu,
    }
}

const PICK_HINT: &str = mark!("Хост, сниппет, туннель, действие или user@адрес:порт");

/// The cross of a tab, a square.
const TAB_CROSS: f32 = 18.;

impl Boxfish {
    pub fn tab_look(&self, window: &Window, cx: &App) -> TabLook {
        TabLook {
            theme: look::terminal_theme(&self.active_theme(window).colors),
            font: self
                .store
                .as_ref()
                .map(|store| store.settings.terminal_font.clone())
                .filter(|font| !font.is_empty())
                .map_or_else(|| cx.theme().mono_font_family.clone(), Into::into),
            options: self
                .store
                .as_ref()
                .map(|store| terminal_options(&store.settings))
                .unwrap_or_default(),
            editor: self.external_editor(),
            versions: self
                .store
                .as_ref()
                .map(|store| (store.dir().to_path_buf(), store.settings.file_versions)),
            stats: self
                .store
                .as_ref()
                .is_none_or(|store| store.settings.server_stats),
            files_sort: self
                .store
                .as_ref()
                .map(|store| store.settings.files_sort)
                .unwrap_or_default(),
            local_favorites: self
                .store
                .as_ref()
                .map(|store| store.settings.local_favorite_folders.clone())
                .unwrap_or_default(),
            reconnect: self
                .store
                .as_ref()
                .is_none_or(|store| store.settings.reconnect),
            notify: self
                .store
                .as_ref()
                .is_none_or(|store| store.settings.command_notifications),
            font_size: self
                .store
                .as_ref()
                .map_or(13, |store| store.settings.terminal_font_size)
                as f32,
            side_width: self
                .store
                .as_ref()
                .map_or(boxfish_core::store::SIDE_WIDTH, |store| {
                    store.settings.side_width
                }) as f32,
        }
    }

    /// The theme or the font size changed: open terminals follow at once.
    pub fn look_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let look = self.tab_look(window, cx);
        for tab in &self.tabs {
            tab.update(cx, |tab, cx| tab.set_look(look.clone(), cx));
        }
    }

    pub fn current_tab(&self) -> Option<&Entity<SessionTab>> {
        self.tabs.get(self.current?)
    }

    /// Opens a tab to the host. Tabs of one host share its connection.
    pub fn connect_to(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_session(id, None, None, window, cx);
    }

    /// With `split` the session stands beside the one on the screen.
    pub(crate) fn open_session(
        &mut self,
        id: &str,
        split: Option<Split>,
        inside: Option<Inside>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self
            .store
            .as_ref()
            .and_then(|store| store.host(id))
            .cloned()
        else {
            return;
        };
        let (env, look) = (self.connect_env.clone(), self.tab_look(window, cx));
        let route = self
            .store
            .as_ref()
            .map_or_else(Vec::new, |store| ssh::route(&host, &store.hosts));
        let tab = cx.new(|cx| SessionTab::new(host, route, env, look, inside, window, cx));
        let view = SnippetView::Session(id.to_string());
        let snippets = self.new_snippets(view, Some(tab.downgrade()), window, cx);
        tab.update(cx, |tab, _| tab.side.snippets = snippets);
        self.tab_watch
            .push(cx.subscribe_in(&tab, window, Self::on_tab_event));
        // The keyboard may come to a pane by Tab, without a click.
        let (id, focus) = (tab.entity_id(), tab.focus_handle(cx));
        self.tab_watch
            .push(cx.on_focus_in(&focus, window, move |this, _, cx| this.pane_focused(id, cx)));
        let at = match split.and_then(|split| self.place_beside(&tab, split)) {
            Some(at) => at,
            None => {
                self.tabs.push(tab);
                self.tabs.len() - 1
            }
        };
        self.mark_tabs(cx);
        self.show_tab(Some(at), window, cx);
    }

    /// Asks which host to open beside the terminal on the screen.
    pub fn ask_split(&mut self, split: Split, window: &mut Window, cx: &mut Context<Self>) {
        if self.switcher.is_some() || !self.can_split(split, cx) {
            return;
        }
        self.open_switcher(window, cx);
        let same = self.current_tab().map(|tab| tab.read(cx).host.id.clone());
        // Enter at once gives one more terminal of the same host.
        let at = self
            .switcher_hosts(cx)
            .iter()
            .position(|host| Some(&host.id) == same.as_ref())
            .unwrap_or(0);
        let containers = self
            .known_containers(cx)
            .is_some_and(|(_, list)| !list.is_empty());
        let placeholder = match containers {
            true => t!("Что открыть рядом: хост, контейнер или user@адрес:порт"),
            false => t!("Что открыть рядом: хост или user@адрес:порт"),
        };
        if let Some(switcher) = &mut self.switcher {
            switcher.split = Some(split);
            switcher.at = at;
            switcher.scroll.scroll_to_item(at);
            switcher.input.update(cx, |input, cx| {
                input.set_placeholder(placeholder, window, cx)
            });
        }
    }

    /// `user@address:port` typed by hand: the host goes to the list and is
    /// connected right away.
    fn connect_typed(
        &mut self,
        host: Host,
        split: Option<Split>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let known = self.store.as_ref().and_then(|store| {
            let found = store
                .hosts
                .iter()
                .find(|other| other.target() == host.target())?;
            Some(found.id.clone())
        });
        let id = match known {
            Some(id) => id,
            None => {
                let id = host.id.clone();
                self.add_host(host, window, cx);
                id
            }
        };
        self.open_session(&id, split, None, window, cx);
    }

    fn on_tab_event(
        &mut self,
        tab: &Entity<SessionTab>,
        event: &TabEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = tab.read(cx).host.id.clone();
        match event {
            #[cfg(any(target_os = "macos", windows))]
            TabEvent::Changed => self.raise_for_question(tab, window, cx),
            #[cfg(not(any(target_os = "macos", windows)))]
            TabEvent::Changed => {}
            // Both cards show what is saved.
            TabEvent::Remembered => {
                self.recheck_secrets(window, cx);
                self.recheck_key_password(window, cx);
            }
            TabEvent::Split(split) => self.ask_split(*split, window, cx),
            TabEvent::Enter(entry) => {
                #[cfg(target_os = "macos")]
                if self.is_guarded_tab(tab, cx) {
                    return self.entry_confirmed(tab, entry.clone(), window, cx);
                }
                self.enter_container(tab, entry.clone(), window, cx);
            }
            #[cfg(target_os = "macos")]
            TabEvent::Reauthenticated => {
                // An owner's yes for the old connection does not cover this one.
                self.person.update(cx, |person, _| person.forget());
            }
            TabEvent::Connected(os) => {
                if let Some(host) = self.store.as_mut().and_then(|store| store.host_mut(&id)) {
                    host.last_used = Some(jiff::Timestamp::now().as_second());
                    if let Some(os) = os {
                        host.os = Some(os.clone());
                    }
                    self.hosts_edited(cx);
                }
                // The tunnels that start by themselves ride this connection.
                if let Some(session) = tab.read(cx).session().cloned()
                    && let Some(tunnels) = &self.tunnels
                {
                    tunnels.update(cx, |tunnels, cx| tunnels.host_connected(&session, cx));
                }
            }
            TabEvent::Docker(request) => {
                #[cfg(target_os = "macos")]
                if self.is_guarded_tab(tab, cx) {
                    return self.docker_confirmed(tab, request.clone(), window, cx);
                }
                tab.update(cx, |tab, cx| tab.run_docker(request.clone(), cx));
            }
            TabEvent::FilesSort(sort) => {
                let sort = *sort;
                self.change_settings(|settings| settings.files_sort = sort, window, cx);
            }
            TabEvent::Favorite { local, path, on } => {
                let on = *on;
                if *local {
                    self.change_settings(
                        |settings| {
                            set_favorite(&mut settings.local_favorite_folders, path, on);
                        },
                        window,
                        cx,
                    );
                } else if let Some(host) = self.store.as_mut().and_then(|store| store.host_mut(&id))
                    && set_favorite(&mut host.favorite_folders, path, on)
                {
                    self.hosts_edited(cx);
                    self.save_now(cx);
                }
            }
            TabEvent::SideWidth(width) => {
                let width = *width;
                if let Some(store) = &mut self.store {
                    store.settings.side_width = width as u16;
                    self.settings_changed = true;
                    self.flush_later(cx);
                }
                for tab in &self.tabs {
                    tab.update(cx, |tab, cx| {
                        tab.look.side_width = width;
                        cx.notify();
                    });
                }
            }
            TabEvent::Problem(text) => self.problem = Some(text.clone().into()),
            TabEvent::Os(os) => {
                if let Some(host) = self.store.as_mut().and_then(|store| store.host_mut(&id))
                    && host.os.as_ref() != Some(os)
                {
                    host.os = Some(os.clone());
                    self.hosts_edited(cx);
                }
            }
            TabEvent::Close => self.remove_tab(tab, window, cx),
            TabEvent::UsePassword => {
                if let Some(host) = self.store.as_mut().and_then(|store| store.host_mut(&id)) {
                    host.auth = AuthMethod::Password;
                    self.hosts_edited(cx);
                }
                tab.update(cx, |tab, cx| tab.start(window, cx));
            }
            TabEvent::ChooseEditor => {
                self.show_tab(None, window, cx);
                self.show_view(View::Settings, window, cx);
                self.show_section(Section::Files, window, cx);
            }
            TabEvent::HostSettings => self.show_host_settings(id, window, cx),
        }
        cx.notify();
    }

    pub fn show_host_settings(&mut self, id: HostId, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tab(None, window, cx);
        self.show_view(crate::app::View::Hosts, window, cx);
        self.select(Some(id), window, cx);
        self.reveal = true;
        self.form.focus_address(window, cx);
        cx.notify();
    }

    /// Hands every open tab the host as it is now: the name and the
    /// environment follow the list, the address a tab is connected to does not.
    pub fn refresh_tabs(&mut self, cx: &mut Context<Self>) {
        let Some(store) = &self.store else {
            return;
        };
        for tab in &self.tabs {
            let id = tab.read(cx).host.id.clone();
            let Some(host) = store.host(&id) else {
                tab.update(cx, |tab, cx| tab.host_removed(cx));
                continue;
            };
            let route = ssh::route(host, &store.hosts);
            if *host != tab.read(cx).host || route != tab.read(cx).route {
                let host = host.clone();
                tab.update(cx, |tab, cx| {
                    tab.host = host;
                    tab.route = route;
                    tab.rename_side(cx);
                    cx.notify();
                });
            }
        }
    }

    /// Shows what a notification told about: the tab of a command, or the line
    /// of the journal about what an agent did.
    pub fn show_announced(&mut self, tag: &str, window: &mut Window, cx: &mut Context<Self>) {
        if ActionNotices::owns(tag) {
            let line = self
                .action_notices
                .update(cx, |notices, _| notices.opened(tag));
            self.show_tab(None, window, cx);
            self.show_view(View::Agents, window, cx);
            if let Some(line) = line {
                self.agents_page
                    .update(cx, |page, cx| page.show_line(&line, window, cx));
            }
            return;
        }
        let Some(id) = tag.strip_prefix(COMMAND_DONE) else {
            return;
        };
        let at = self
            .tabs
            .iter()
            .position(|tab| tab.entity_id().to_string() == id);
        if at.is_some() {
            self.show_tab(at, window, cx);
        }
    }

    /// `None` is the host list.
    pub fn show_tab(&mut self, at: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let at = at.filter(|at| *at < self.tabs.len());
        self.save_now(cx);
        self.stop_key_change();
        self.current = at;
        self.sync_tiles(cx);
        for (ix, tab) in self.tabs.iter().enumerate() {
            let on = at == Some(ix);
            tab.update(cx, |tab, cx| {
                tab.active = on;
                if on {
                    tab.focus_content(window, cx);
                }
            });
        }
        match at {
            Some(at) => {
                if let Some(item) = self.strip().iter().position(|shown| *shown == at) {
                    self.tab_scroll.scroll_to_item(item);
                }
            }
            None => self.list_focus.focus(window, cx),
        }
        cx.notify();
    }

    pub fn step_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let strip = self.strip();
        let count = strip.len();
        if count == 0 {
            return;
        }
        let current = strip.iter().position(|shown| Some(*shown) == self.current);
        let next = match (current, forward) {
            (Some(at), true) => (at + 1) % count,
            (Some(at), false) => (at + count - 1) % count,
            (None, true) => 0,
            (None, false) => count - 1,
        };
        self.show_tab(Some(strip[next]), window, cx);
    }

    /// Closes the tab in the strip with every terminal on it.
    fn close_strip_tab(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let mates = self.mates(at);
        if mates.len() < 2 {
            return self.close_tab(at, window, cx);
        }
        let live = mates.iter().filter(|tab| tab.read(cx).is_live()).count();
        let lost: Vec<String> = mates
            .iter()
            .flat_map(|tab| {
                let tab = tab.read(cx);
                let name = tab.title();
                tab.losses(cx)
                    .into_iter()
                    .map(move |lost| t!("«{name}»: {lost}", name = name, lost = lost))
            })
            .collect();
        let close = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            for tab in &mates {
                this.remove_tab(tab, window, cx);
            }
        };
        if live == 0 && lost.is_empty() {
            return close(self, window, cx);
        }
        let mut text = Vec::new();
        if live > 0 {
            text.push(t!(
                "Открыто оболочек: {live}. Они завершатся вместе с тем, что в них запущено.",
                live = live
            ));
        }
        if !lost.is_empty() {
            text.push(t!("Пропадут: {}.", lost.join("; ")));
        }
        self.ask_to_close(
            t!("Закрыть вкладку со всеми терминалами?").into(),
            text.join(" "),
            t!("Закрыть всё"),
            window,
            cx,
            close,
        );
    }

    /// Closes a session; a live shell or unsaved work asks first.
    pub fn close_tab(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(at).cloned() else {
            return;
        };
        let state = tab.read(cx);
        let lost = state.losses(cx);
        if !state.is_live() && lost.is_empty() {
            return self.remove_tab(&tab, window, cx);
        }
        let title = SharedString::from(t!("Закрыть «{}»?", state.title()));
        let mut text = Vec::new();
        if state.is_live() {
            text.push(match state.inside {
                // Docker may leave a program of a shell that is gone.
                Some(_) => t!(
                    "Оболочка в контейнере закроется. Запущенное в ней Docker может оставить работать."
                )
                .to_string(),
                None => t!("Оболочка на сервере завершится вместе с тем, что в ней запущено.")
                    .to_string(),
            });
        }
        if !lost.is_empty() {
            text.push(t!("Пропадут: {}.", lost.join(", ")));
        }
        if state.side.tunnels > 0 {
            text.push(t!("Включённые туннели продолжат работать.").to_string());
        }
        self.ask_to_close(
            title,
            text.join(" "),
            t!("Закрыть"),
            window,
            cx,
            move |this, window, cx| this.remove_tab(&tab, window, cx),
        );
    }

    fn ask_to_close(
        &mut self,
        title: SharedString,
        text: String,
        ok: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        confirmed: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let this = cx.entity();
        let confirmed = Rc::new(confirmed);
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (this, confirmed) = (this.clone(), confirmed.clone());
            dialog
                .title(title.clone())
                .description(text.clone())
                .button_props(
                    DialogButtonProps::default()
                        .show_cancel(true)
                        .cancel_text(t!("Отмена"))
                        .ok_text(ok)
                        .ok_variant(ButtonVariant::Danger),
                )
                .on_ok(move |_, window, cx| {
                    this.update(cx, |this, cx| confirmed(this, window, cx));
                    true
                })
        });
    }

    pub fn remove_tab(
        &mut self,
        tab: &Entity<SessionTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.tabs.iter().position(|other| other == tab) else {
            return;
        };
        let heir = self.leave_grid(tab.entity_id());
        let closed = self.tabs.remove(at);
        closed.update(cx, |tab, _| {
            tab.shutdown();
            tab.drop_waiters();
        });
        let next = match self.current {
            Some(current) if current == at => {
                // The others on the same tab go first.
                let heir = heir
                    .and_then(|heir| self.tabs.iter().position(|other| other.entity_id() == heir));
                heir.or(self.tabs.len().checked_sub(1).map(|last| at.min(last)))
            }
            Some(current) if current > at => Some(current - 1),
            other => other,
        };
        self.show_tab(next, window, cx);
    }

    /// The open tab of a host with a live shell, for whoever needs its
    /// connection ([`SessionTab::session`]) or what its terminal shows
    /// ([`SessionTab::screen_text`]). The tab on the screen goes first; a tab
    /// that stayed on an address the host no longer has does not count.
    pub fn live_tab(&self, host_id: &str, cx: &App) -> Option<Entity<SessionTab>> {
        let host = self.store.as_ref()?.host(host_id)?;
        self.current_tab()
            .into_iter()
            .chain(&self.tabs)
            .find(|tab| {
                let tab = tab.read(cx);
                // A shell in a container is not the terminal of the host: agents
                // and snippets must not take one for the other.
                tab.inside.is_none()
                    && tab.is_live()
                    && tab.session().is_some_and(|session| session.matches(host))
            })
            .cloned()
    }

    /// What an agent may read as the terminal of a host. Nothing once the
    /// shell has ended, even while its last screen is still shown.
    pub fn screen_for_agents(&self, host_id: &str, cx: &App) -> Option<TerminalSnapshot> {
        let tab = self.live_tab(host_id, cx)?;
        let tab = tab.read(cx);
        Some(TerminalSnapshot {
            target: tab.session()?.target(),
            text: tab.screen_text(cx),
        })
    }

    pub fn live_tabs(&self, cx: &App) -> usize {
        self.tabs
            .iter()
            .filter(|tab| tab.read(cx).is_live())
            .count()
    }

    /// Closing the window asks once about everything it would end: live
    /// shells, unsaved work and tunnels. Returns whether it may close now.
    pub fn may_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let live = self.live_tabs(cx);
        let lost: Vec<String> = self
            .tabs
            .iter()
            .flat_map(|tab| {
                let tab = tab.read(cx);
                let name = tab.host.name.clone();
                tab.losses(cx)
                    .into_iter()
                    .map(move |lost| t!("«{name}»: {lost}", name = name, lost = lost))
            })
            .collect();
        let tunnels = self.tunnels_on(cx);
        if self.closing || (live == 0 && lost.is_empty() && tunnels.is_empty()) {
            return true;
        }
        let (title, ok) = closing_words(live);
        let mut text = Vec::new();
        match live {
            0 => {}
            1 => {
                let tab = self.tabs.iter().find(|tab| tab.read(cx).is_live());
                let name = tab.map_or(String::new(), |tab| tab.read(cx).title());
                text.push(t!(
                    "Открыта оболочка «{name}». Она завершится вместе с тем, что в ней запущено.",
                    name = name
                ));
            }
            _ => {
                text.push(t!("Все они завершатся вместе с тем, что в них запущено.").to_string());
            }
        }
        if !lost.is_empty() {
            text.push(t!("Пропадут: {}.", lost.join("; ")));
        }
        if !tunnels.is_empty() {
            text.push(t!("Выключатся туннели: {}.", tunnels.join(", ")));
        }
        // A second press of the close button must not stack a second question.
        if !window.has_active_dialog(cx) {
            self.ask_to_close(
                title.into(),
                text.join(" "),
                ok,
                window,
                cx,
                |this, window, _| {
                    this.closing = true;
                    window.remove_window();
                },
            );
        }
        false
    }

    // ---- The strip in the title bar ----

    fn tab_item(&self, at: usize, tab: &SessionTab, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let on = self.current == Some(at);
        let mates = self.mates(at);
        let several = mates.len() > 1;
        let production = mates
            .iter()
            .any(|tab| tab.read(cx).host.environment == Environment::Production);
        let (state, dot) = state_dot(&tab.phase, cx);
        // Long names are cut on the tab and shown in full on hover. A tab of
        // several terminals is named by the host of the one worked in.
        let name = SharedString::from(match several {
            true => tab.host.name.clone(),
            false => tab.title(),
        });
        let spoken = match several {
            true => t!("{}, {}, терминалов: {}", name, state, mates.len()),
            false => format!("{name}, {state}"),
        };
        h_flex()
            .id(SharedString::from(format!("tab-{at}")))
            .test_support()
            .role(Role::Tab)
            .aria_label(spoken)
            .aria_selected(on)
            .relative()
            .flex_none()
            .h_full()
            .max_w(px(220.))
            .gap(px(6.))
            .px(px(10.))
            .border_r_1()
            .border_color(theme.border)
            .text_size(px(13.5))
            .map(|this| {
                if on {
                    this.bg(theme.background).text_color(theme.foreground)
                } else {
                    this.text_color(theme.muted_foreground)
                        .hover(|this| this.text_color(theme.foreground))
                }
            })
            .when(on || production, |this| {
                this.child(div().absolute().top_0().left_0().right_0().h(px(2.)).bg(
                    if production {
                        theme.danger
                    } else {
                        theme.primary
                    },
                ))
            })
            .on_mouse_down(MouseButton::Left, keep_press)
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.close_strip_tab(at, window, cx);
                }),
            )
            .on_click(cx.listener(move |this, _, window, cx| this.show_tab(Some(at), window, cx)))
            .tooltip({
                let name = name.clone();
                move |window, cx| component::tooltip::Tooltip::new(name.clone()).build(window, cx)
            })
            // As wide as the cross on the other side: the name stands exactly
            // in the middle.
            .child(
                h_flex()
                    .flex_none()
                    .w(px(TAB_CROSS))
                    .justify_center()
                    // Small letters stand lower than the middle of a line.
                    .child(dot.relative().top(px(1.))),
            )
            .child(div().min_w_0().truncate().child(name))
            .when(several, |this| {
                this.child(
                    div()
                        .flex_none()
                        .px(px(5.))
                        .rounded(px(4.))
                        .bg(theme.accent)
                        .text_size(px(11.5))
                        .child(mates.len().to_string()),
                )
            })
            .child(
                h_flex()
                    .id(SharedString::from(format!("tab-close-{at}")))
                    .test_support()
                    .role(Role::Button)
                    .aria_label(t!("Закрыть вкладку"))
                    .relative()
                    .top(px(1.))
                    .flex_none()
                    .size(px(TAB_CROSS))
                    .justify_center()
                    .rounded(px(4.))
                    .hover(|this| this.bg(theme.accent).text_color(theme.foreground))
                    .child(Icon::new(IconName::X).size(px(13.)))
                    .on_mouse_down(MouseButton::Left, keep_press)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_strip_tab(at, window, cx);
                    })),
            )
    }

    /// Home, the tabs and the plus. What is left of the bar moves the window.
    pub fn tab_strip(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let logo = logo(24., window, cx);
        let theme = cx.theme();
        let home = self.current.is_none();
        // Room for the three window buttons, on whichever side they are, and a
        // piece of bar to drag.
        let room = (f32::from(window.viewport_size().width) - 48. - 36. - 200.).max(120.);
        let plus = || Icon::new(IconName::Plus).size(px(17.)).into_any_element();
        let new_tab = with_hint(t!("Новое подключение"), "quick_open", false, cx);
        let corner = |id: &'static str, width: f32, face: AnyElement, label: SharedString| {
            h_flex()
                .id(id)
                .test_support()
                .role(Role::Button)
                .aria_label(label.clone())
                .flex_none()
                .h_full()
                .w(px(width))
                .justify_center()
                .text_color(theme.muted_foreground)
                .on_mouse_down(MouseButton::Left, keep_press)
                .child(face)
                .tooltip(move |window, cx| {
                    component::tooltip::Tooltip::new(label.clone()).build(window, cx)
                })
        };
        h_flex()
            .h_full()
            .min_w_0()
            .child(
                corner("home", 48., logo.into_any_element(), t!("Хосты").into())
                    .relative()
                    .border_r_1()
                    .border_color(theme.border)
                    .hover(|this| this.bg(theme.background))
                    // The logo keeps its colours, so the open page is told by
                    // the ground and a line under it.
                    .when(home, |this| {
                        this.bg(theme.background).child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left(px(10.))
                                .right(px(10.))
                                .h(px(2.))
                                .rounded(px(1.))
                                .bg(theme.primary),
                        )
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.show_tab(None, window, cx);
                        this.show_view(crate::app::View::Hosts, window, cx);
                    })),
            )
            .child(
                h_flex()
                    .id("tabs")
                    .role(Role::TabList)
                    .h_full()
                    .flex_shrink(1.)
                    .min_w_0()
                    .max_w(px(room))
                    .track_scroll(&self.tab_scroll)
                    .overflow_x_scroll()
                    .children(
                        self.strip()
                            .into_iter()
                            .map(|at| self.tab_item(at, self.tabs[at].read(cx), cx)),
                    ),
            )
            .child(
                corner("new-tab", 36., plus(), new_tab)
                    .hover(|this| this.text_color(theme.foreground))
                    .on_click(cx.listener(|this, _, window, cx| this.open_switcher(window, cx))),
            )
    }

    // ---- The quick picker ----

    pub fn open_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.switcher.is_some() {
            return;
        }
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder(boxfish_lang::get(PICK_HINT)));
        let watch =
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        if let Some(switcher) = &mut this.switcher {
                            switcher.at = 0;
                            switcher.scroll.scroll_to_item(0);
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.switcher_enter(window, cx),
                    _ => {}
                },
            );
        input.update(cx, |input, cx| input.focus(window, cx));
        self.switcher = Some(Switcher {
            input,
            at: 0,
            scroll: ScrollHandle::new(),
            split: None,
            _watch: watch,
        });
        cx.notify();
    }

    pub fn close_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.switcher.take().is_none() {
            return;
        }
        match self.current_tab().cloned() {
            Some(tab) => tab.update(cx, |tab, cx| tab.focus_content(window, cx)),
            None => self.list_focus.focus(window, cx),
        }
        cx.notify();
    }

    fn switcher_query(&self, cx: &App) -> String {
        self.switcher.as_ref().map_or(String::new(), |switcher| {
            switcher.input.read(cx).value().to_string()
        })
    }

    fn switcher_hosts(&self, cx: &App) -> Vec<&Host> {
        let Some(store) = &self.store else {
            return Vec::new();
        };
        store
            .grouped(&self.switcher_query(cx))
            .into_iter()
            .flat_map(|(_, hosts)| hosts)
            .filter(|host| !host.address.trim().is_empty())
            .take(60)
            .collect()
    }

    /// The rows of the picker, top to bottom.
    fn picks(&self, cx: &App) -> Vec<Found> {
        let mut found: Vec<Found> = self
            .switcher_hosts(cx)
            .into_iter()
            .map(|host| Found {
                group: t!("Хосты"),
                id: format!("pick-{}", host.id).into(),
                name: host.name.clone().into(),
                about: host.target().into(),
                goal: Goal::Host(host.id.clone()),
            })
            .collect();
        // Beside a terminal go hosts and the containers of this tab's server.
        if self.switcher.as_ref().is_some_and(|it| it.split.is_none()) {
            found.extend(self.palette_found(&self.switcher_query(cx), cx));
        } else {
            found.extend(self.containers_found(&self.switcher_query(cx), cx));
        }
        found
    }

    fn pick(&mut self, goal: Goal, window: &mut Window, cx: &mut Context<Self>) {
        match goal {
            Goal::Host(id) => self.switch_to(&id, window, cx),
            Goal::Container(id, name) => {
                let split = self.switcher.as_ref().and_then(|switcher| switcher.split);
                let source = self.known_containers(cx).map(|(tab, _)| tab);
                let beside = self.current_tab().map(Entity::entity_id);
                self.close_switcher(window, cx);
                if let (Some(split), Some(source), Some(beside)) = (split, source, beside) {
                    source.update(cx, |tab, cx| {
                        tab.ask_enter(id, name, Place::Split(split, beside), window, cx)
                    });
                }
            }
            goal => {
                self.close_switcher(window, cx);
                self.palette_go(goal, window, cx);
            }
        }
    }

    fn tab_of(&self, id: &HostId, cx: &App) -> Option<usize> {
        self.tabs.iter().position(|tab| {
            let tab = tab.read(cx);
            &tab.host.id == id && tab.inside.is_none()
        })
    }

    /// A host with an open tab is shown; any other is connected.
    fn switch_to(&mut self, id: &HostId, window: &mut Window, cx: &mut Context<Self>) {
        let split = self.switcher.take().and_then(|switcher| switcher.split);
        match self.tab_of(id, cx).filter(|_| split.is_none()) {
            Some(at) => self.show_tab(Some(at), window, cx),
            None => self.open_session(id, split, None, window, cx),
        }
    }

    fn switcher_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.switcher.as_ref().map(|switcher| switcher.at) else {
            return;
        };
        let picked = self.picks(cx).get(at).map(|found| found.goal.clone());
        if let Some(goal) = picked {
            self.pick(goal, window, cx);
        } else if let Some(host) = parse_target(&self.switcher_query(cx)) {
            let split = self.switcher.take().and_then(|switcher| switcher.split);
            self.connect_typed(host, split, window, cx);
        }
    }

    fn pick_row(
        &self,
        at: usize,
        found: &Found,
        on: bool,
        beside: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let host = match &found.goal {
            Goal::Host(id) => self.store.as_ref().and_then(|store| store.host(id)),
            _ => None,
        };
        let open = host.is_some_and(|host| !beside && self.tab_of(&host.id, cx).is_some());
        let code = matches!(
            found.goal,
            Goal::Host(_) | Goal::Snippet(_) | Goal::Container(..)
        );
        let whale = matches!(found.goal, Goal::Container(..)).then(|| {
            Icon::default()
                .path(crate::assets::WHALE)
                .size(px(18.))
                .flex_none()
                .text_color(theme.muted_foreground)
        });
        let goal = found.goal.clone();
        let about = div()
            .min_w_0()
            .truncate()
            .text_color(theme.muted_foreground)
            .map(|this| match code {
                true => this
                    .font_family(theme.mono_font_family.clone())
                    .text_size(px(13.)),
                false => this.text_size(px(12.5)),
            })
            .map(|this| match found.goal {
                Goal::Snippet(_) => this.child(command_line(&found.about, cx)),
                _ => this.child(found.about.clone()),
            });
        h_flex()
            .id(found.id.clone())
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(found.name.clone())
            .aria_selected(on)
            .flex_none()
            .h(px(36.))
            .mx(px(6.))
            .px_2()
            .gap_3()
            .rounded(theme.radius)
            .map(|this| match on {
                true => this.bg(theme.list_active),
                false => this.hover(|this| this.bg(theme.list_hover)),
            })
            .children(host.map(|host| os_badge(host.os.as_ref(), 22., cx)))
            .children(whale)
            .child(
                div()
                    .flex_none()
                    .max_w(relative(if host.is_some() { 0.5 } else { 0.65 }))
                    .truncate()
                    .child(found.name.clone()),
            )
            .map(|this| match host {
                Some(_) => this.child(about.flex_1()),
                None => this.child(div().flex_1()).child(about),
            })
            .when(open, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .child(t!("открыт")),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                if let Some(switcher) = &mut this.switcher {
                    switcher.at = at;
                }
                this.pick(goal.clone(), window, cx)
            }))
            .into_any_element()
    }

    pub fn switcher_view(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let switcher = self.switcher.as_ref()?;
        let theme = cx.theme();
        let picks = self.picks(cx);
        let count = picks.len();
        let typed = parse_target(&self.switcher_query(cx));
        let beside = switcher.split.is_some();
        // The names of the groups say nothing while there are only hosts.
        let named = picks
            .iter()
            .any(|found| !matches!(found.goal, Goal::Host(_)));
        let mut rows = Vec::new();
        // Where each pick is among the rows, to scroll to it.
        let mut places = Vec::new();
        for (at, found) in picks.iter().enumerate() {
            if named && (at == 0 || picks[at - 1].group != found.group) {
                rows.push(
                    div()
                        .flex_none()
                        .px_4()
                        .pt_2()
                        .pb_1()
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .child(found.group)
                        .into_any_element(),
                );
            }
            places.push(rows.len());
            rows.push(self.pick_row(at, found, switcher.at == at, beside, cx));
        }
        let empty = match (&typed, count) {
            (_, 1..) => None,
            (Some(host), 0) => Some(t!("Enter подключит к {}", host.target())),
            (None, 0) => Some(t!("Ничего не нашлось. Можно набрать user@адрес:порт").to_string()),
        };
        let hint = |text: &'static str| div().flex_none().child(text);
        let panel = v_flex()
            .id("switcher")
            .test_support()
            .w_full()
            .max_w(px(540.))
            .mx_4()
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .rounded(px(10.))
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                let by: isize = match event.keystroke.key.as_str() {
                    "down" => 1,
                    "up" => -1,
                    "escape" => {
                        this.close_switcher(window, cx);
                        return cx.stop_propagation();
                    }
                    _ => return,
                };
                if let Some(switcher) = &mut this.switcher
                    && count > 0
                {
                    switcher.at = switcher.at.saturating_add_signed(by).min(count - 1);
                    switcher.scroll.scroll_to_item(places[switcher.at]);
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .child(
                div().p_2().child(
                    Input::new(&switcher.input)
                        .id("switcher-input")
                        .large()
                        .aria_label(boxfish_lang::get(PICK_HINT))
                        .prefix(
                            Icon::new(IconName::Search)
                                .size(px(16.))
                                .text_color(theme.muted_foreground),
                        ),
                ),
            )
            .child(
                v_flex()
                    .id("switcher-list")
                    .role(Role::ListBox)
                    .max_h(px(330.))
                    .pb_2()
                    .track_scroll(&switcher.scroll)
                    .overflow_y_scroll()
                    .children(rows)
                    .children(empty.map(|text| {
                        div()
                            .id("switcher-empty")
                            .test_support()
                            .px_4()
                            .py_3()
                            .text_color(theme.muted_foreground)
                            .child(text)
                    })),
            )
            .child(
                h_flex()
                    .gap_4()
                    .px_4()
                    .py_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_size(px(12.5))
                    .text_color(theme.muted_foreground)
                    .child(hint(t!("↑↓ выбрать")))
                    .child(hint(match beside {
                        true => t!("Enter открыть рядом"),
                        false => match picks.get(switcher.at).map(|found| &found.goal) {
                            Some(Goal::Snippet(_)) => t!("Enter вставить в терминал"),
                            Some(Goal::Tunnel(_)) => t!("Enter переключить"),
                            Some(Goal::Command(_)) => t!("Enter выполнить"),
                            _ => t!("Enter открыть"),
                        },
                    }))
                    .child(hint(t!("Esc закрыть"))),
            );
        Some(
            h_flex()
                .id("switcher-shade")
                .absolute()
                .inset_0()
                .occlude()
                .items_start()
                .justify_center()
                .pt(px(76.))
                .bg(theme.overlay)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.close_switcher(window, cx)),
                )
                .child(panel),
        )
    }
}

/// The title and the button of the question in `may_close_window`. Closing
/// the window on the Mac only hides it, so there the question is about quitting.
pub(crate) fn closing_words(live: usize) -> (String, &'static str) {
    let mac = cfg!(target_os = "macos");
    let title = match live {
        0 | 1 if mac => t!("Завершить Boxfish?").to_string(),
        0 | 1 => t!("Закрыть Boxfish?").to_string(),
        _ if mac => t!("Завершить Boxfish? Открыто оболочек: {live}", live = live),
        _ => t!("Закрыть Boxfish? Открыто оболочек: {live}", live = live),
    };
    let ok = match live {
        _ if mac => t!("Завершить"),
        0 | 1 => t!("Закрыть"),
        _ => t!("Закрыть всё"),
    };
    (title, ok)
}
