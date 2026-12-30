//! Snippets and tunnels against an SSH server inside this process, filled
//! with invented data. Nothing leaves 127.0.0.1.
//!
//! ```sh
//! cargo run -p boxfish-tools --example demo
//! ```
//!
//! For screenshots: `BOXFISH_DEMO_THEME=light`,
//! `BOXFISH_DEMO_VIEW=session|host|snippets|tunnels`, `BOXFISH_DEMO_EMPTY=1`,
//! `BOXFISH_DEMO_PANE=240` and `BOXFISH_DEMO_OFFSCREEN=1` (the window is never
//! shown; drive it with the `driver` feature).

extern crate gpui_kit as gpui;

#[path = "../../core/tests/common/mod.rs"]
mod server;

use boxfish_core::model::{AuthMethod, Environment, Host, Snippet, Tunnel};
use boxfish_core::ssh::{self, ConnectEvent, ConnectOptions, Session, known_hosts};
use boxfish_core::store::Store;
use boxfish_core::theme::{Color, DEFAULT_LIGHT_THEME, Palette, built_in};
use boxfish_tools::{
    Connector, SnippetEvent, SnippetView, Snippets, Tunnels, TunnelsEvent, TunnelsPage,
};
use gpui_kit::{
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _, Theme, ThemeMode, button::Button, h_flex,
        v_flex,
    },
    *,
};
use server::{ServerOptions, TestServer, USER};
use std::collections::HashMap;
use std::net::TcpListener;
use std::rc::Rc;

fn connect(server: &TestServer, host: &Host, dir: &std::path::Path) -> Session {
    let known = dir.join("known_hosts");
    let key = server.state.options.host_keys[0].public_key();
    known_hosts::learn(&known, "127.0.0.1", server.port, key).unwrap();
    let options = ConnectOptions {
        password: Some("correct horse".into()),
        known_hosts: Some(known),
        ssh_dir: Some(dir.join("ssh")),
        use_agent: false,
        detect_os: false,
        ..ConnectOptions::default()
    };
    let mut connecting = ssh::connect(host, options);
    loop {
        match connecting.events.recv_blocking() {
            Some(ConnectEvent::Connected(connected)) => return connected.session,
            Some(ConnectEvent::Failed(error)) => panic!("{error}"),
            Some(_) => {}
            None => panic!("the connection ended without a result"),
        }
    }
}

/// The demo connects everything up front; an application connects here.
struct Ready(HashMap<String, Session>);

impl Connector for Ready {
    fn connect(&self, host: &Host, _: &mut Window, _: &mut App) -> Task<Result<Session, String>> {
        Task::ready(
            self.0
                .get(&host.id)
                .cloned()
                .ok_or_else(|| "Не удалось подключиться к серверу".into()),
        )
    }
}

fn data(store: &mut Store, port: u16, busy: u16, empty: bool) {
    for (id, name, environment) in [
        ("web", "web", Environment::Normal),
        ("db", "db-main", Environment::Production),
        ("nas", "nas", Environment::Normal),
    ] {
        let mut host = Host::new(name, "127.0.0.1");
        host.id = id.into();
        host.port = port;
        host.user = USER.into();
        host.auth = AuthMethod::Password;
        host.environment = environment;
        store.hosts.push(host);
    }
    if empty {
        return;
    }
    let mut next = 0;
    let mut snippet = |name: &str, command: &str| {
        next += 1;
        Snippet {
            id: format!("s{next}"),
            name: name.into(),
            command: command.into(),
        }
    };
    store.hosts[0].snippets = vec![
        snippet("Логи приложения", "tail -f /srv/shop/logs/app.log"),
        snippet("Перезапуск магазина", "sudo systemctl restart shop"),
        snippet("Обновить код", "cd /srv/shop\ngit pull\nnpm ci"),
    ];
    store.hosts[1].snippets = vec![
        snippet("Размер баз", "psql -c '\\l+'"),
        snippet(
            "Активные запросы дольше минуты по всем базам",
            "psql -c \"select pid, now() - query_start as age, state, query from pg_stat_activity where state <> 'idle' and now() - query_start > interval '1 minute' order by age desc\"",
        ),
    ];
    store.shared_snippets = vec![
        snippet("Место на дисках", "df -h"),
        snippet("Что занимает порты", "sudo ss -ltnp"),
    ];
    let tunnel = |id: &str, name: &str, host: &str, local_port, remote_port| Tunnel {
        id: id.into(),
        name: name.into(),
        host_id: host.into(),
        local_port,
        remote_host: "localhost".into(),
        remote_port,
        autostart: false,
    };
    store.tunnels = vec![
        tunnel("t1", "База магазина", "db", 15433, 5432),
        tunnel("t2", "Панель NAS", "nas", 18080, 5000),
        tunnel("t3", "Очередь задач", "web", busy, 6379),
        tunnel(
            "t4",
            "Метрики с очень длинным названием для проверки узкого окна",
            "web",
            19090,
            9090,
        ),
    ];
}

/// The part of the application's theme mapping these views use.
fn apply(p: &Palette, cx: &mut App) {
    let hsla = |c: Color| Hsla::from(rgb(c.to_u32()));
    let dark = p.background.is_dark();
    Theme::update(cx, |theme| {
        theme.mode = if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
    });
    Theme::update(cx, |theme| {
        theme.radius = px(6.);
        theme.radius_lg = px(10.);
        theme.mono_font_family = "Cascadia Mono".into();
        let t = &mut theme.colors;
        t.background = hsla(p.background);
        t.foreground = hsla(p.text);
        t.border = hsla(p.line);
        t.input = hsla(p.line);
        t.muted = hsla(p.raised);
        t.muted_foreground = hsla(p.text_dim);
        t.popover = hsla(p.raised);
        t.popover_foreground = hsla(p.text);
        t.accent = hsla(p.selection);
        t.accent_foreground = hsla(p.text);
        t.ring = hsla(p.accent);
        t.caret = hsla(p.accent);
        t.selection = hsla(p.accent).opacity(0.35);
        t.link = hsla(p.accent);
        t.drag_border = hsla(p.accent);
        t.list_active = hsla(p.selection);
        t.button = hsla(p.raised);
        t.button_foreground = hsla(p.text);
        t.button_hover = hsla(p.raised.mix(p.text, 0.08));
        t.secondary = hsla(p.raised);
        t.secondary_foreground = hsla(p.text);
        t.secondary_hover = hsla(p.selection);
        t.secondary_active = hsla(p.selection);
        t.primary = hsla(p.accent);
        t.primary_foreground = hsla(p.accent.readable_text());
        t.button_primary = t.primary;
        t.button_primary_foreground = t.primary_foreground;
        t.danger = hsla(p.red);
        t.danger_foreground = hsla(p.red.readable_text());
        t.button_danger = t.danger;
        t.button_danger_foreground = t.danger_foreground;
        t.success = hsla(p.green);
        t.info = hsla(p.blue);
        t.switch = hsla(p.line.mix(p.text_dim, 0.5));
        t.switch_thumb = hsla(if dark { p.text } else { p.background });
        t.scrollbar = transparent_black();
        t.scrollbar_thumb = hsla(p.text_dim).opacity(0.35);
        t.overlay = black().opacity(if dark { 0.55 } else { 0.3 });
    });
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    Session,
    Host,
    Snippets,
    Tunnels,
}

struct Demo {
    store: Store,
    view: View,
    pane: f32,
    session: Entity<Snippets>,
    host: Entity<Snippets>,
    page: Entity<Snippets>,
    tunnels: Entity<Tunnels>,
    tunnels_page: Entity<TunnelsPage>,
    session_host: &'static str,
    terminal: Vec<String>,
    _subscriptions: Vec<Subscription>,
    _server: TestServer,
    _busy: TcpListener,
    _dir: tempfile::TempDir,
}

impl Demo {
    fn snippet_event(&mut self, event: &SnippetEvent, cx: &mut Context<Self>) {
        match event {
            SnippetEvent::Change(change) => {
                change.apply(&mut self.store);
                self.store.save_hosts().unwrap();
                for list in [&self.session, &self.host, &self.page] {
                    list.update(cx, |list, cx| list.set_data(&self.store, cx));
                }
            }
            // A real window hands the text to `TerminalView::paste_text`.
            SnippetEvent::Paste { text, .. } => self.terminal.push(format!("$ {text}")),
            SnippetEvent::Run { command, .. } => self.terminal.push(format!("$ {command} ⏎")),
            SnippetEvent::Dismissed => {}
        }
        cx.notify();
    }

    fn switch(
        &self,
        id: &'static str,
        label: &'static str,
        view: View,
        cx: &mut Context<Self>,
    ) -> Button {
        Button::new(id)
            .small()
            .flex_none()
            .label(label)
            .selected(self.view == view)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.view = view;
                cx.notify();
            }))
    }
}

impl Render for Demo {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let terminal = || {
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .p_4()
                .gap_1()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(13.))
                .text_color(cx.theme().muted_foreground)
        };
        let prompt = format!("deploy@{}:~$", self.session_host);
        let body = match self.view {
            View::Session => h_flex()
                .size_full()
                .child(
                    terminal()
                        .child(prompt)
                        .children(self.terminal.iter().map(|line| div().child(line.clone()))),
                )
                .child(
                    div()
                        .flex_none()
                        .w(px(self.pane))
                        .h_full()
                        .border_l_1()
                        .border_color(cx.theme().border)
                        .child(self.session.clone()),
                )
                .into_any_element(),
            View::Host => h_flex()
                .size_full()
                .child(terminal().child("Список хостов"))
                .child(
                    div()
                        .flex_none()
                        .w(px(self.pane))
                        .h_full()
                        .border_l_1()
                        .border_color(cx.theme().border)
                        .child(self.host.clone()),
                )
                .into_any_element(),
            View::Snippets => self.page.clone().into_any_element(),
            View::Tunnels => self.tunnels_page.clone().into_any_element(),
        };
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                h_flex()
                    .flex_none()
                    .gap_1()
                    .p_1()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(self.switch("demo-session", "Сессия", View::Session, cx))
                    .child(self.switch("demo-host", "Хост", View::Host, cx))
                    .child(self.switch("demo-snippets", "Сниппеты", View::Snippets, cx))
                    .child(self.switch("demo-tunnels", "Туннели", View::Tunnels, cx))
                    .child(div().flex_1())
                    .child(
                        Button::new("demo-db")
                            .small()
                            .flex_none()
                            .label("Боевой хост")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.session_host = "db-main";
                                this.terminal.clear();
                                this.session.update(cx, |list, cx| {
                                    list.set_view(SnippetView::Session("db".into()), cx)
                                });
                                cx.notify();
                            })),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body))
    }
}

fn main() {
    let server = TestServer::start(ServerOptions::default());
    let dir = tempfile::Builder::new()
        .prefix("boxfish-tools-demo-")
        .tempdir()
        .unwrap();
    let busy = TcpListener::bind("127.0.0.1:0").unwrap();
    let variable = |name: &str| std::env::var(name).ok();
    let (mut store, _) = Store::open(dir.path().join("data")).unwrap();
    data(
        &mut store,
        server.port,
        busy.local_addr().unwrap().port(),
        variable("BOXFISH_DEMO_EMPTY").is_some(),
    );
    let sessions = store
        .hosts
        .iter()
        .map(|host| (host.id.clone(), connect(&server, host, dir.path())))
        .collect();

    let theme = variable("BOXFISH_DEMO_THEME").unwrap_or_else(|| "dracula".into());
    let pane = variable("BOXFISH_DEMO_PANE")
        .and_then(|w| w.parse().ok())
        .unwrap_or(310.);
    let view = match variable("BOXFISH_DEMO_VIEW").as_deref() {
        Some("host") => View::Host,
        Some("snippets") => View::Snippets,
        Some("tunnels") => View::Tunnels,
        _ => View::Session,
    };
    let offscreen = variable("BOXFISH_DEMO_OFFSCREEN").is_some();

    gpui_kit::application()
        .with_assets(boxfish_tools::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            boxfish_tools::init(cx);
            let themes = built_in();
            let id = match theme.as_str() {
                "light" => DEFAULT_LIGHT_THEME,
                other => other,
            };
            let palette = themes.iter().find(|t| t.id == id).unwrap_or(&themes[0]);
            apply(&palette.colors, cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(960.), px(620.)), cx)),
                focus: !offscreen,
                show: !offscreen,
                titlebar: Some(TitlebarOptions {
                    title: Some("Boxfish tools demo".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let open = gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    let list = |view, window: &mut Window, cx: &mut Context<Demo>| {
                        cx.new(|cx| Snippets::new(view, &store, window, cx))
                    };
                    let session = list(SnippetView::Session("web".into()), window, cx);
                    let host = list(SnippetView::HostTab("web".into()), window, cx);
                    let page = list(SnippetView::Page, window, cx);
                    let tunnels = cx.new(|cx| Tunnels::new(Rc::new(Ready(sessions)), &store, cx));
                    let tunnels_page = cx.new(|cx| TunnelsPage::new(tunnels.clone(), cx));
                    let mut subscriptions: Vec<Subscription> = [&session, &host, &page]
                        .into_iter()
                        .map(|list| {
                            cx.subscribe(list, |this: &mut Demo, _, event, cx| {
                                this.snippet_event(event, cx)
                            })
                        })
                        .collect();
                    subscriptions.push(cx.subscribe(
                        &tunnels_page,
                        |this: &mut Demo, _, event, cx| {
                            let TunnelsEvent::Change(change) = event;
                            change.apply(&mut this.store);
                            this.store.save_tunnels().unwrap();
                            this.tunnels.update(cx, |t, cx| t.set_data(&this.store, cx));
                        },
                    ));
                    Demo {
                        store,
                        view,
                        pane,
                        session,
                        host,
                        page,
                        tunnels,
                        tunnels_page,
                        session_host: "web",
                        terminal: Vec::new(),
                        _subscriptions: subscriptions,
                        _server: server,
                        _busy: busy,
                        _dir: dir,
                    }
                })
            });
            open.detach_and_log_err(cx);
        });
}
