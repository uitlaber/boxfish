//! The agents page and the request card, with an invented agent and an SSH
//! server inside this process. Nothing leaves 127.0.0.1.
//!
//! ```sh
//! cargo run -p boxfish-agents --example demo
//! ```
//!
//! The agent asks a few things at the start and waits for your answers.
//! `BOXFISH_DEMO_LANGUAGE=en` speaks English.
//! `BOXFISH_DEMO_AGENT` and `BOXFISH_DEMO_HOST` name the agent and the
//! production host, to see how long names fit.
//! `BOXFISH_DEMO_THEME=light` picks the light theme, `BOXFISH_DEMO_OFFSCREEN=1`
//! never shows the window (drive it with the `driver` feature). The window
//! also listens for real agents: the data folder printed at the start goes
//! into `BOXFISH_DATA_DIR` of `boxfish mcp`.

extern crate gpui_kit as gpui;

#[path = "../../core/tests/common/mod.rs"]
mod server;

use boxfish_agents::{Agents, AgentsConfig, AgentsPage, PassStrips, RequestCard};
use boxfish_core::model::{AgentAccess, Environment, Host};
use boxfish_core::ssh::known_hosts;
use boxfish_core::theme::{Color, Palette, built_in};
use boxfish_mcp::{Broker, Endpoint, Limits, TerminalSnapshot};
use gpui_kit::{
    component::{ActiveTheme as _, Theme, ThemeMode},
    *,
};
use rmcp::ServiceExt as _;
use rmcp::model::{CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation};
use russh::keys::{Algorithm, ssh_key::LineEnding};
use serde_json::{Value, json};
use server::{ServerOptions, TestServer, USER, new_key};
use std::time::Duration;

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
        t.sidebar = hsla(p.sidebar);
        t.list_hover = hsla(p.background.mix(p.selection, 0.55));
        t.button = hsla(p.raised);
        t.button_foreground = hsla(p.text);
        t.button_hover = hsla(p.raised.mix(p.text, 0.08));
        t.secondary = hsla(p.raised);
        t.secondary_foreground = hsla(p.text);
        t.secondary_hover = hsla(p.selection);
        t.secondary_active = hsla(p.selection);
        t.primary = hsla(p.accent);
        t.primary_foreground = hsla(p.accent.readable_text());
        t.primary_hover = hsla(p.accent.mix(p.text, 0.12));
        t.primary_active = hsla(p.accent.mix(p.text, 0.2));
        t.button_primary = t.primary;
        t.button_primary_hover = t.primary_hover;
        t.button_primary_active = t.primary_active;
        t.button_primary_foreground = t.primary_foreground;
        t.danger = hsla(p.red);
        t.danger_foreground = hsla(p.red.readable_text());
        t.button_danger = t.danger;
        t.button_danger_foreground = t.danger_foreground;
        t.success = hsla(p.green);
        t.tab_bar_segmented = hsla(p.sidebar);
        t.tab_active = hsla(p.selection);
        t.tab_active_foreground = hsla(p.text);
        t.tab_foreground = hsla(p.text_dim);
        t.scrollbar = transparent_black();
        t.scrollbar_thumb = hsla(p.text_dim).opacity(0.35);
        t.overlay = black().opacity(if dark { 0.55 } else { 0.3 });
    });
}

struct Demo {
    strips: Entity<PassStrips>,
    page: Entity<AgentsPage>,
    card: Entity<RequestCard>,
    _server: TestServer,
}

impl Render for Demo {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_size(px(14.))
            .child(self.strips.clone())
            .child(div().flex().flex_1().min_h_0().child(self.page.clone()))
            .child(self.card.clone())
    }
}

fn host(id: &str, name: &str, port: u16, access: AgentAccess) -> Host {
    let mut host = Host::new(name, "127.0.0.1");
    host.id = id.into();
    host.port = port;
    host.user = USER.into();
    host.set_agent_access(access);
    host
}

/// What the invented agent does. Each call waits for its answer.
fn script() -> Vec<(&'static str, Value)> {
    let deploy = "cd /srv/shop && git pull --ff-only\nnpm ci && npm run build\nsudo systemctl \
                  restart shop-backend";
    vec![
        ("list_hosts", json!({})),
        (
            "run_command",
            json!({"host": "lab", "command": "cat /etc/os-release", "reason": "Узнаю систему"}),
        ),
        (
            "run_command",
            json!({"host": "shop", "command": deploy,
                   "reason": "Выкладываю исправление корзины, о котором ты просил"}),
        ),
        (
            "write_file",
            json!({"host": "shop", "path": "/home/tester/deploy.log",
                   "content": "2026-12-24 выкладка корзины\nсборка прошла\n",
                   "reason": "Записываю, что выкладка прошла"}),
        ),
        (
            "run_command",
            json!({"host": "live", "command": "systemctl status shop-backend --no-pager",
                   "reason": "Проверяю, что боевой сервис жив"}),
        ),
        (
            "read_terminal",
            json!({"host": "shop", "reason": "Смотрю, что на экране"}),
        ),
    ]
}

fn start_agent(broker: Broker) {
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let (ours, theirs) = tokio::io::duplex(1 << 20);
            broker.serve_stream(theirs);
            let config = ClientConfig::new(
                ClientCapabilities::default(),
                Implementation::new(
                    std::env::var("BOXFISH_DEMO_AGENT").unwrap_or_else(|_| "Claude Code".into()),
                    "2.1",
                ),
            );
            let Ok(agent) = config.serve(ours).await else {
                return;
            };
            let calls = script().into_iter().map(|(tool, arguments)| {
                let peer = agent.peer().clone();
                async move {
                    let Value::Object(arguments) = arguments else {
                        return;
                    };
                    let params = CallToolRequestParams::new(tool).with_arguments(arguments);
                    let _ = peer.call_tool(params).await;
                }
            });
            // The first two need no answer; the rest queue up on the card.
            for call in calls {
                tokio::spawn(call);
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            std::future::pending::<()>().await;
        });
    });
}

fn main() {
    let key = new_key(Algorithm::Ed25519);
    let server = TestServer::start(ServerOptions {
        authorized: vec![key.public_key().clone()],
        ..ServerOptions::default()
    });
    let dir = std::env::temp_dir().join(format!("boxfish-agents-demo-{}", std::process::id()));
    let ssh_dir = dir.join("ssh");
    let data = dir.join("data");
    std::fs::create_dir_all(&ssh_dir).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let text = key.to_openssh(LineEnding::LF).unwrap();
    std::fs::write(ssh_dir.join("id_ed25519"), text.as_bytes()).unwrap();
    let known = dir.join("known_hosts");
    let server_key = server.state.options.host_keys[0].public_key();
    known_hosts::learn(&known, "127.0.0.1", server.port, server_key).unwrap();
    eprintln!("BOXFISH_DATA_DIR={}", data.display());

    let variable = |name: &str| std::env::var(name).ok();
    let theme = variable("BOXFISH_DEMO_THEME").unwrap_or_else(|| "dracula".into());
    let offscreen = variable("BOXFISH_DEMO_OFFSCREEN").is_some();
    let language = variable("BOXFISH_DEMO_LANGUAGE").unwrap_or_else(|| "ru".into());
    boxfish_lang::set_language(boxfish_lang::Language::chosen(&language));
    let port = server.port;
    let name = variable("BOXFISH_DEMO_HOST").unwrap_or_else(|| "Касса".into());
    let mut live = host("live", &name, port, AgentAccess::Ask);
    live.environment = Environment::Production;
    let hosts = vec![
        host("shop", "Магазин", port, AgentAccess::Ask),
        host("lab", "Стенд", port, AgentAccess::Allow),
        live,
        host("home", "Домашний", port, AgentAccess::None),
    ];
    let screen_target = hosts[0].target();
    let config = AgentsConfig {
        listen: Endpoint::for_data_dir(&data).ok(),
        dir: Some(data),
        exe: std::env::current_exe().unwrap(),
        known_hosts: Some(known),
        ssh_dir: Some(ssh_dir),
        use_agent: false,
        secrets: None,
        limits: Limits::default(),
        clock: Default::default(),
        telegram: None,
    };

    gpui_kit::application()
        .with_assets(boxfish_agents::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let themes = built_in();
            let id = match theme.as_str() {
                "light" => boxfish_core::theme::DEFAULT_LIGHT_THEME,
                other => other,
            };
            let palette = themes.iter().find(|t| t.id == id).unwrap_or(&themes[0]);
            apply(&palette.colors, cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1000.), px(680.)), cx)),
                window_min_size: Some(size(px(380.), px(360.))),
                focus: !offscreen,
                show: !offscreen,
                titlebar: Some(TitlebarOptions {
                    title: Some("Boxfish agents demo".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    let agents = cx.new(|cx| {
                        let mut agents = Agents::new(config, hosts, cx);
                        agents.set_screen(move |host_id, _| {
                            (host_id == "shop").then(|| TerminalSnapshot {
                                target: screen_target.clone(),
                                text: "tester@shop:~$ uptime\n 12:31 up 3 days\n".into(),
                            })
                        });
                        agents
                    });
                    start_agent(agents.read(cx).broker().clone());
                    Demo {
                        strips: cx.new(|cx| PassStrips::new(agents.clone(), cx)),
                        page: cx.new(|cx| AgentsPage::new(agents.clone(), window, cx)),
                        card: cx.new(|cx| RequestCard::new(agents, window, cx)),
                        _server: server,
                    }
                })
            })
            .detach_and_log_err(cx);
        });
    let _ = std::fs::remove_dir_all(&dir);
}
