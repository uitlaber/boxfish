//! The main window: its state, saving, the title bar and the navigation.

use crate::{
    details::{DetailsTab, HostForm},
    grid::{Grid, Side, Split},
    hotkeys::{self, HotkeysPage},
    keys_page::KeysState,
    look,
    session::{ConnectEnv, Phase, SessionTab},
    settings::{Section, ThemeEditor},
    tabs::Switcher,
    tools::AppConnector,
};
use boxfish_agents::{
    ActionNotices, Agents, AgentsConfig, AgentsEvent, AgentsPage, PassStrips, RequestCard,
};
use boxfish_core::{
    kept::KeptKeys,
    model::HostId,
    store::Store,
    text::error_text,
    theme::{Theme, built_in},
};
use boxfish_files::{ExternalEditor, installed_editors};
use boxfish_tools::{SnippetView, Snippets, Tunnels, TunnelsEvent, TunnelsPage};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, TitleBar,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::InputState,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::{rc::Rc, time::Duration};

actions!(
    boxfish,
    [
        FindHost,
        SelectNext,
        SelectPrevious,
        SelectLeft,
        SelectRight,
        OpenSelected,
        DeleteSelected,
        QuickOpen,
        NextTab,
        PreviousTab,
        CloseTab,
        FindInTerminal,
        SplitRight,
        SplitDown,
        PaneLeft,
        PaneRight,
        PaneUp,
        PaneDown,
        ShowHosts
    ]
);

/// To the tab at this place in the strip, from zero.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = boxfish, no_json)]
pub struct GoToTab(pub usize);

pub const HOSTS_CONTEXT: &str = "BoxfishHosts";

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("down", SelectNext, Some(HOSTS_CONTEXT)),
        KeyBinding::new("up", SelectPrevious, Some(HOSTS_CONTEXT)),
        KeyBinding::new("left", SelectLeft, Some(HOSTS_CONTEXT)),
        KeyBinding::new("right", SelectRight, Some(HOSTS_CONTEXT)),
        KeyBinding::new("enter", OpenSelected, Some(HOSTS_CONTEXT)),
        KeyBinding::new("delete", DeleteSelected, Some(HOSTS_CONTEXT)),
    ]);
    if cfg!(target_os = "macos") {
        // Keyboards of a Mac often have no key that deletes forward.
        cx.bind_keys([KeyBinding::new(
            "cmd-backspace",
            DeleteSelected,
            Some(HOSTS_CONTEXT),
        )]);
    }
    #[cfg(target_os = "macos")]
    crate::mac::bind_keys(cx);
    // The ones a person may change.
    hotkeys::init(cx);
}

/// The text of the window. The host list measures its names with it before
/// the frame has it in the style.
pub(crate) const TEXT_SIZE: Pixels = px(14.);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Hosts,
    Keys,
    Snippets,
    Tunnels,
    Agents,
    Settings,
}

pub struct Boxfish {
    pub store: Option<Store>,
    pub view: View,
    pub selected: Option<HostId>,
    pub search: Entity<InputState>,
    pub list_focus: FocusHandle,
    pub list_scroll: ScrollHandle,
    /// The names in the host list as the last frame laid them out, cut and
    /// all: a test cannot read painted text otherwise.
    #[cfg(test)]
    pub(crate) host_names:
        std::cell::RefCell<std::collections::HashMap<boxfish_core::model::HostId, TextLayout>>,
    /// Scroll the selected host into view at the next frame.
    pub reveal: bool,
    pub form: HostForm,
    /// What the host card shows.
    pub details_tab: DetailsTab,
    /// The lists of snippets and the tunnels; absent when the data did not open.
    pub host_snippets: Option<Entity<Snippets>>,
    pub snippets_page: Option<Entity<Snippets>>,
    pub tunnels: Option<Entity<Tunnels>>,
    pub tunnels_page: Option<Entity<TunnelsPage>>,
    pub editor: Option<ThemeEditor>,
    /// The part of the settings on the screen.
    pub section: Section,
    pub hotkeys: HotkeysPage,
    /// Fonts for the terminal, once somebody looked at the list.
    pub terminal_fonts: Option<Rc<[SharedString]>>,
    /// Editors on this computer.
    pub editors: Rc<[ExternalEditor]>,
    /// A problem the user must know about, shown under the title bar.
    pub problem: Option<SharedString>,
    /// Every open session. The ones that share a tab stand together.
    pub tabs: Vec<Entity<SessionTab>>,
    /// How the sessions of a divided tab stand.
    pub grids: Vec<Grid<EntityId>>,
    /// The session the person works in; `None` is the host list.
    pub current: Option<usize>,
    pub tab_scroll: ScrollHandle,
    pub tab_watch: Vec<Subscription>,
    pub switcher: Option<Switcher>,
    pub connect_env: ConnectEnv,
    /// The page of the kept keys, and the list of them the host card uses.
    pub keys: KeysState,
    pub agents: Entity<Agents>,
    pub agents_page: Entity<AgentsPage>,
    /// What agents ask for, over any screen.
    pub request_card: Entity<RequestCard>,
    /// What agents did without asking, told through the system.
    pub action_notices: Entity<ActionNotices>,
    /// What agents may do for a while without asking, under the tabs.
    pass_strips: Entity<PassStrips>,
    #[cfg(target_os = "macos")]
    pub dock: crate::dock::Dock,
    #[cfg(any(target_os = "macos", windows))]
    pub menu_bar: crate::menu_bar::MenuBar,
    #[cfg(target_os = "macos")]
    pub person: Entity<crate::person::Person>,
    /// The user agreed to close the window with live shells.
    pub closing: bool,
    hosts_changed: bool,
    pub settings_changed: bool,
    save_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Boxfish {
    pub fn new(
        opened: Result<(Store, Vec<std::path::PathBuf>)>,
        agents: AgentsConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (store, problem) = match opened {
            Ok((store, damaged)) => {
                let problem = damaged.first().map(|path| {
                    t!(
                        "Часть данных повреждена. Старый файл сохранён: {}",
                        path.display()
                    )
                    .into()
                });
                (Some(store), problem)
            }
            Err(error) => {
                eprintln!("{error:#}");
                let text = t!("Данные Boxfish не открылись: {}", error_text(&error));
                (None, Some(text.into()))
            }
        };
        let connect_env = ConnectEnv {
            keys: store.as_ref().map(|store| KeptKeys::new(store.dir())),
            ..ConnectEnv::default()
        };
        if let Some(store) = &store {
            hotkeys::apply(&store.settings.shortcuts, cx);
        }
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Найти хост")));
        let mut subscriptions = Self::watch_search(&search, window, cx);
        let (form, form_subscriptions) = HostForm::new(window, cx);
        subscriptions.extend(form_subscriptions);
        let (keys, key_subscriptions) = KeysState::new(window, cx);
        subscriptions.extend(key_subscriptions);
        subscriptions.push(cx.observe_window_appearance(window, |this, window, cx| {
            this.show_theme(window, cx);
        }));
        subscriptions.push(cx.on_release(|this, _| {
            this.flush_quietly();
        }));
        subscriptions.push(cx.on_app_quit(|this, _| {
            this.flush_quietly();
            async {}
        }));

        let app = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            app.update(cx, |this, cx| {
                #[cfg(any(target_os = "macos", windows))]
                if this.put_away(window, cx) {
                    return false;
                }
                this.may_close_window(window, cx)
            })
            .unwrap_or(true)
        });

        #[cfg(target_os = "macos")]
        crate::mac::watch(window, cx.weak_entity(), cx);

        if let Some(store) = &store {
            let dir = store.dir().to_path_buf();
            let now = jiff::Timestamp::now().as_millisecond() as u64;
            cx.background_spawn(async move { boxfish_core::versions::expire(&dir, now) })
                .detach();
        }
        let hosts = store.as_ref().map(|store| store.hosts.clone());
        let app = cx.weak_entity();
        let keep = store
            .as_ref()
            .is_some_and(|store| store.settings.agent_replies);
        let agents = cx.new(|cx| {
            let mut agents = Agents::new(agents, hosts.unwrap_or_default(), cx);
            agents.keep_replies(keep);
            agents.set_screen(move |host_id, cx| {
                app.upgrade()?.read(cx).screen_for_agents(host_id, cx)
            });
            agents
        });
        let pass_strips = cx.new(|cx| PassStrips::new(agents.clone(), cx));
        let agents_page = cx.new(|cx| AgentsPage::new(agents.clone(), window, cx));
        let notify = store
            .as_ref()
            .is_none_or(|store| store.settings.agent_notifications);
        let request_card = cx.new(|cx| {
            let mut card = RequestCard::new(agents.clone(), window, cx);
            card.set_notify(notify, cx);
            card
        });
        let tell = store
            .as_ref()
            .is_none_or(|store| store.settings.agent_action_notifications);
        let dir = store.as_ref().map(|store| store.dir().to_path_buf());
        let dir = dir
            .or_else(|| boxfish_core::store::default_dir().ok())
            .unwrap_or_default();
        let action_notices =
            cx.new(|cx| ActionNotices::new(&agents, request_card.clone(), &dir, tell, cx));
        // The system has one listener: this one answers for the agents too.
        let (handle, app) = (window.window_handle(), cx.weak_entity());
        cx.on_system_notification_response(move |response, cx| {
            let app = app.clone();
            let _ = handle.update(cx, |_, window, cx| {
                #[cfg(target_os = "macos")]
                crate::mac::bring_forward(window, cx);
                #[cfg(windows)]
                crate::tray::bring_forward(window, cx);
                #[cfg(not(any(target_os = "macos", windows)))]
                window.activate_window();
                let _ = app.update(cx, |app, cx| app.show_announced(&response.tag, window, cx));
            });
        });
        subscriptions.push(cx.observe(&agents, |this, _agents, cx| {
            #[cfg(target_os = "macos")]
            this.dock.show_waiting(_agents.read(cx).waiting().len());
            this.mark_tabs(cx);
            cx.notify();
        }));
        let tunnels = store.as_ref().map(|store| {
            let connector = Rc::new(AppConnector(cx.weak_entity()));
            cx.new(|cx| Tunnels::new(connector, store, cx))
        });
        let tunnels_page = tunnels.as_ref().map(|tunnels| {
            let page = cx.new(|cx| TunnelsPage::new(tunnels.clone(), cx));
            subscriptions.push(cx.subscribe(&page, |this, _, event: &TunnelsEvent, cx| {
                this.on_tunnels(event, cx)
            }));
            subscriptions.push(cx.observe(tunnels, |this, _, cx| {
                this.mark_tabs(cx);
                cx.notify();
            }));
            page
        });
        subscriptions.push(cx.subscribe_in(
            &agents_page,
            window,
            |this, _, event: &AgentsEvent, window, cx| {
                if let AgentsEvent::OpenHost(id) = event {
                    this.show_host_settings(id.clone(), window, cx);
                }
            },
        ));

        let mut this = Self {
            store,
            view: View::Hosts,
            selected: None,
            search,
            list_focus: cx.focus_handle(),
            list_scroll: ScrollHandle::new(),
            #[cfg(test)]
            host_names: Default::default(),
            reveal: false,
            form,
            details_tab: DetailsTab::Settings,
            host_snippets: None,
            snippets_page: None,
            tunnels,
            tunnels_page,
            editor: None,
            section: Section::Look,
            hotkeys: HotkeysPage::new(window, cx),
            terminal_fonts: None,
            editors: installed_editors().into(),
            problem,
            tabs: Vec::new(),
            grids: Vec::new(),
            current: None,
            tab_scroll: ScrollHandle::new(),
            tab_watch: Vec::new(),
            switcher: None,
            connect_env,
            keys,
            agents,
            agents_page,
            request_card,
            action_notices,
            pass_strips,
            #[cfg(target_os = "macos")]
            dock: Default::default(),
            #[cfg(any(target_os = "macos", windows))]
            menu_bar: Default::default(),
            #[cfg(target_os = "macos")]
            person: cx.new(|_| crate::person::Person::new()),
            closing: false,
            hosts_changed: false,
            settings_changed: false,
            save_task: None,
            _subscriptions: subscriptions,
        };
        #[cfg(target_os = "macos")]
        {
            let card = this.request_card.clone();
            let watch = crate::dock::watch(&mut this, &card, window, cx);
            this._subscriptions.push(watch);
            let watch = crate::menu_bar::watch(&mut this, window, cx);
            this._subscriptions.extend(watch);
            this.guard_agents(cx);
        }
        #[cfg(windows)]
        {
            let watch = crate::menu_bar::watch(&mut this, window, cx);
            this._subscriptions.extend(watch);
        }
        window.set_window_title("Boxfish");
        this.show_theme(window, cx);
        this.snippets_page = this.new_snippets(SnippetView::Page, None, window, cx);
        // Pointed at a host as soon as one is selected.
        this.host_snippets =
            this.new_snippets(SnippetView::HostTab(HostId::default()), None, window, cx);
        let first = this
            .store
            .as_ref()
            .and_then(|store| Some(store.grouped("").first()?.1.first()?.id.clone()));
        this.select(first, window, cx);
        this.list_focus.focus(window, cx);
        this
    }

    pub fn active_theme(&self, window: &Window) -> Theme {
        let dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        match &self.store {
            Some(store) => store.active_theme(dark),
            None => built_in().remove(0),
        }
    }

    pub fn show_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        look::apply(&self.active_theme(window).colors, cx);
        self.look_changed(window, cx);
        cx.notify();
    }

    /// Shows a failed save instead of losing it silently.
    pub fn report<T>(&mut self, result: Result<T>, cx: &mut Context<Self>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(error) => {
                eprintln!("{error:#}");
                self.problem = Some(capitalized(&error_text(&error)).into());
                cx.notify();
                None
            }
        }
    }

    /// Saves the hosts shortly after the last change, so typing does not
    /// write the file at every key.
    pub fn hosts_edited(&mut self, cx: &mut Context<Self>) {
        self.hosts_changed = true;
        self.refresh_tabs(cx);
        self.tell_agents(cx);
        self.sync_tools(cx);
        self.flush_later(cx);
    }

    /// Writes what has changed shortly, once the changes stop coming.
    pub fn flush_later(&mut self, cx: &mut Context<Self>) {
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            this.update(cx, |this, cx| {
                let result = this.flush();
                this.report(result, cx);
            })
            .ok();
        }));
        cx.notify();
    }

    /// Agents work by the hosts as they are now: call after any change.
    pub fn tell_agents(&mut self, cx: &mut Context<Self>) {
        if let Some(store) = &self.store {
            let hosts = store.hosts.clone();
            self.agents
                .update(cx, |agents, cx| agents.set_hosts(hosts, cx));
        }
    }

    fn flush(&mut self) -> Result<()> {
        if let Some(store) = &self.store {
            if self.settings_changed {
                store.save_settings()?;
                self.settings_changed = false;
            }
            if self.hosts_changed {
                store.save_hosts()?;
                self.hosts_changed = false;
            }
            if let Some(editor) = &mut self.editor {
                editor.save(self.store.as_mut().unwrap())?;
            }
        }
        Ok(())
    }

    fn flush_quietly(&mut self) {
        if let Err(error) = self.flush() {
            eprintln!("{error:#}");
        }
    }

    pub fn save_soon(&mut self, cx: &mut Context<Self>) {
        let changed = self.hosts_changed;
        self.hosts_edited(cx);
        self.hosts_changed = changed;
    }

    pub fn save_now(&mut self, cx: &mut Context<Self>) {
        let result = self.flush();
        self.report(result, cx);
    }

    pub fn is_narrow(window: &Window) -> bool {
        window.viewport_size().width <= px(800.)
    }

    pub fn nav_width(window: &Window) -> f32 {
        if Self::is_narrow(window) { 48. } else { 158. }
    }

    pub fn show_view(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        self.save_now(cx);
        self.commit_key_name(window, cx);
        self.editor = None;
        self.stop_key_change();
        self.view = view;
        if view == View::Hosts {
            self.list_focus.focus(window, cx);
        }
        self.page_shown(window, cx);
        cx.notify();
    }

    /// Reads again what the cards of the page in front say: it may have changed
    /// while another one was shown.
    pub fn page_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.view {
            View::Keys => self.recheck_key_password(window, cx),
            View::Hosts => self.recheck_secrets(window, cx),
            _ => return,
        }
        self.refresh_keys(window, cx);
    }

    /// With no pane on that side the key goes to whoever else wants it.
    fn pane_key(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        if self.switcher.is_some() || !self.go_beside(side, window, cx) {
            cx.propagate();
        }
    }

    fn title_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        // macOS draws its window buttons over the left end of the bar, but not
        // in full screen.
        let buttons = cfg!(target_os = "macos") && !window.is_fullscreen();
        TitleBar::new()
            .h(px(40.))
            .pl(px(if buttons { 80. } else { 0. }))
            .child(self.tab_strip(window, cx))
    }

    fn nav_item(
        &self,
        view: View,
        icon: IconName,
        label: &'static str,
        narrow: bool,
        waiting: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let on = self.view == view;
        let theme = cx.theme();
        let passes = view == View::Agents && !self.agents.read(cx).passes().is_empty();
        let mut spoken = match waiting {
            0 => label.to_string(),
            n => t!("{label}, ждут ответа: {n}", label = label, n = n),
        };
        if passes {
            spoken.push_str(t!(", есть временное разрешение"));
        }
        let timer = || {
            Icon::new(IconName::Timer)
                .size(px(if narrow || waiting > 0 { 12. } else { 14. }))
                .flex_none()
                .text_color(theme.danger)
        };
        let badge = (waiting > 0).then(|| {
            h_flex()
                .flex_none()
                .justify_center()
                .h(px(if narrow { 14. } else { 16. }))
                .min_w(px(if narrow { 14. } else { 16. }))
                .px(px(if narrow { 3. } else { 4. }))
                .rounded_full()
                .bg(theme.primary)
                .text_color(theme.primary_foreground)
                .text_size(px(if narrow { 10. } else { 11. }))
                .font_weight(FontWeight::SEMIBOLD)
                .child(match waiting {
                    0..=99 => waiting.to_string(),
                    _ => "99+".to_string(),
                })
        });
        h_flex()
            .id(match view {
                View::Hosts => "nav-hosts",
                View::Keys => "nav-keys",
                View::Snippets => "nav-snippets",
                View::Tunnels => "nav-tunnels",
                View::Agents => "nav-agents",
                View::Settings => "nav-settings",
            })
            .test_support()
            .role(Role::Button)
            .aria_label(spoken)
            .tab_index(0)
            .relative()
            .h(px(32.))
            .gap(px(10.))
            .rounded(theme.radius)
            .text_color(if on {
                theme.foreground
            } else {
                theme.muted_foreground
            })
            .when(on, |this| this.bg(theme.accent))
            .hover(|this| this.text_color(theme.foreground))
            .focus_visible(|this| this.border_1().border_color(theme.ring))
            .child(Icon::new(icon).size(px(16.)))
            .map(|this| {
                if narrow {
                    this.justify_center()
                        .tooltip(move |window, cx| {
                            component::tooltip::Tooltip::new(label).build(window, cx)
                        })
                        .children(badge.map(|badge| badge.absolute().top(px(0.)).right(px(-3.))))
                        .when(passes, |this| {
                            this.child(timer().absolute().bottom(px(1.)).right(px(0.)))
                        })
                } else {
                    this.px(px(10.))
                        .child(div().flex_1().min_w_0().truncate().child(label))
                        // Close to each other: the name needs the rest.
                        .when(passes || waiting > 0, |this| {
                            this.child(
                                h_flex()
                                    .flex_none()
                                    .gap(px(3.))
                                    .when(passes, |this| this.child(timer()))
                                    .children(badge),
                            )
                        })
                }
            })
            .on_click(cx.listener(move |this, _, window, cx| this.show_view(view, window, cx)))
    }

    fn nav(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = Self::is_narrow(window);
        let waiting = self.agents.read(cx).waiting().len();
        v_flex()
            .flex_none()
            .h_full()
            .w(px(Self::nav_width(window)))
            .px(px(if narrow { 6. } else { 8. }))
            .py(px(10.))
            .gap(px(2.))
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .child(self.nav_item(View::Hosts, IconName::Server, t!("Хосты"), narrow, 0, cx))
            .child(self.nav_item(View::Keys, IconName::Key, t!("Ключи"), narrow, 0, cx))
            .child(self.nav_item(
                View::Snippets,
                IconName::CodeXml,
                t!("Сниппеты"),
                narrow,
                0,
                cx,
            ))
            .child(self.nav_item(
                View::Tunnels,
                IconName::ArrowLeftRight,
                t!("Туннели"),
                narrow,
                0,
                cx,
            ))
            .child(self.nav_item(
                View::Agents,
                IconName::Bot,
                t!("Агенты"),
                narrow,
                waiting,
                cx,
            ))
            .child(div().flex_1())
            .child(self.nav_item(
                View::Settings,
                IconName::Settings2,
                t!("Настройки"),
                narrow,
                0,
                cx,
            ))
    }

    fn problem_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let text = self.problem.clone()?;
        Some(
            h_flex()
                .flex_none()
                .gap_3()
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().sidebar)
                .child(
                    Icon::new(IconName::CircleAlert)
                        .size(px(16.))
                        .text_color(cx.theme().danger),
                )
                .child(div().flex_1().min_w_0().child(text))
                .child(
                    Button::new("close-problem")
                        .ghost()
                        .small()
                        .icon(IconName::X)
                        .tooltip(t!("Закрыть"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.problem = None;
                            cx.notify();
                        })),
                ),
        )
    }
}

fn page<V: Render>(view: Option<Entity<V>>) -> AnyElement {
    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .children(view)
        .into_any_element()
}

pub fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

impl Render for Boxfish {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match (self.current_tab().cloned(), self.grid_view(cx)) {
            (Some(tab), Some(grid)) => tab.update(cx, |tab, cx| tab.around_grid(grid, window, cx)),
            (Some(tab), None) => tab.into_any_element(),
            (None, _) => {
                let view = match self.view {
                    View::Hosts => self.hosts_view(window, cx).into_any_element(),
                    View::Keys => self.keys_view(window, cx).into_any_element(),
                    View::Agents => self.agents_page.clone().into_any_element(),
                    View::Settings => self.settings_view(window, cx).into_any_element(),
                    View::Snippets => page(self.snippets_page.clone()),
                    View::Tunnels => page(self.tunnels_page.clone()),
                };
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .items_stretch()
                    .child(self.nav(window, cx))
                    .child(view)
                    .into_any_element()
            }
        };
        // The card of an agent stands beside the pane of a tab, not on it.
        let pane = self.current_tab().map_or(0., |tab| {
            let tab = tab.read(cx);
            match (&tab.phase, tab.side.pane) {
                (Phase::Live | Phase::Ended(_), Some(_)) => tab.pane_width(window),
                _ => 0.,
            }
        });
        v_flex()
            .relative()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_size(TEXT_SIZE)
            .on_action(cx.listener(|this, _: &FindHost, window, cx| {
                if this.current.is_some() || this.switcher.is_some() {
                    return cx.propagate();
                }
                // The keys page has a search of its own.
                let search = match this.view {
                    View::Keys => this.keys.search.clone(),
                    _ => this.search.clone(),
                };
                if this.view != View::Keys {
                    this.show_view(View::Hosts, window, cx);
                }
                search.update(cx, |search, cx| search.focus(window, cx));
            }))
            .on_action(
                cx.listener(|this, _: &QuickOpen, window, cx| this.open_switcher(window, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowHosts, window, cx| {
                if this.switcher.is_some() {
                    return cx.propagate();
                }
                this.show_tab(None, window, cx);
                this.show_view(View::Hosts, window, cx);
            }))
            .on_action(cx.listener(|this, tab: &GoToTab, window, cx| {
                match this.strip().get(tab.0).copied() {
                    Some(at) if this.switcher.is_none() => this.show_tab(Some(at), window, cx),
                    _ => cx.propagate(),
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.step_tab(true, window, cx)))
            .on_action(
                cx.listener(|this, _: &PreviousTab, window, cx| this.step_tab(false, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &CloseTab, window, cx| match this.current {
                    Some(at) if this.switcher.is_none() => this.close_tab(at, window, cx),
                    _ => cx.propagate(),
                }),
            )
            .on_action(cx.listener(|this, _: &FindInTerminal, window, cx| {
                if let Some(tab) = this.current_tab().cloned() {
                    tab.update(cx, |tab, cx| tab.open_search(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &SplitRight, window, cx| {
                this.ask_split(Split::Right, window, cx)
            }))
            .on_action(cx.listener(|this, _: &SplitDown, window, cx| {
                this.ask_split(Split::Down, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &PaneLeft, window, cx| this.pane_key(Side::Left, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PaneRight, window, cx| {
                    this.pane_key(Side::Right, window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &PaneUp, window, cx| this.pane_key(Side::Up, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &PaneDown, window, cx| this.pane_key(Side::Down, window, cx)),
            )
            .child(self.title_bar(window, cx))
            .children(self.problem_bar(cx))
            // The page of the agents has the list instead.
            .when(
                self.current.is_some() || self.view != View::Agents,
                |this| this.child(self.pass_strips.clone()),
            )
            .child(body)
            .children(self.switcher_view(cx))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .right(px(pane))
                    .child(self.request_card.clone()),
            )
    }
}
