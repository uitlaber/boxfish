//! UI tests of the agents inside the window: a real MCP client, a real SSH
//! connection of a tab and the card a person answers.

use crate::{
    app::View,
    session_tests::{
        common::{ServerOptions, TestServer, USER},
        connect, log_in, screen, see, server_host, tabs, type_line, type_password, wait,
    },
    tests::{Opened, open},
};
use boxfish_agents::GUARD;
use boxfish_core::model::{AgentAccess, Environment, Host};
use gpui_kit::{Focusable as _, TestAppContext, px, size, test::TestWindowExt as _};
use rmcp::{
    ServiceExt as _,
    model::{CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation},
    service::{RoleClient, RunningService},
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::task::JoinHandle;

pub(crate) struct Agent {
    runtime: tokio::runtime::Runtime,
    running: RunningService<RoleClient, ClientConfig>,
}

type Call = JoinHandle<(bool, String)>;

impl Agent {
    pub(crate) fn join(opened: &Opened, cx: &mut TestAppContext) -> Self {
        let broker = opened
            .read(cx, |app| app.agents.clone())
            .read_with(cx, |agents, _| agents.broker().clone());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        broker.serve_stream(theirs);
        let config = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("Проверочный агент", "1.0"),
        );
        let running = runtime
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(20), config.serve(ours)).await
            })
            .expect("the agent connects in time")
            .unwrap();
        Self { runtime, running }
    }

    pub(crate) fn start(&self, tool: &'static str, arguments: Value) -> Call {
        let peer = self.running.peer().clone();
        let Value::Object(arguments) = arguments else {
            panic!("arguments must be an object");
        };
        self.runtime.spawn(async move {
            let params = CallToolRequestParams::new(tool).with_arguments(arguments);
            let result = peer.call_tool(params).await.unwrap();
            let text = result
                .content
                .iter()
                .filter_map(|block| block.as_text())
                .map(|text| text.text.as_str())
                .collect::<String>();
            (result.is_error != Some(true), text)
        })
    }

    pub(crate) fn reply(
        &self,
        opened: &Opened,
        cx: &mut TestAppContext,
        call: Call,
    ) -> (bool, String) {
        wait(opened, cx, "the agent's reply", |_, _| call.is_finished());
        self.runtime.block_on(call).unwrap()
    }

    fn ask(
        &self,
        opened: &Opened,
        cx: &mut TestAppContext,
        tool: &'static str,
        arguments: Value,
    ) -> (bool, String) {
        let call = self.start(tool, arguments);
        self.reply(opened, cx, call)
    }
}

pub(crate) fn run(host: &str, command: &str) -> Value {
    json!({"host": host, "command": command, "reason": "Проверяю"})
}

fn read(host: &str) -> Value {
    json!({"host": host, "reason": "Смотрю"})
}

pub(crate) fn with_access(mut host: Host, access: AgentAccess) -> Host {
    host.set_agent_access(access);
    host
}

pub(crate) fn change(
    opened: &Opened,
    cx: &mut TestAppContext,
    id: &str,
    edit: impl FnOnce(&mut Host),
) {
    let app = opened.app.clone();
    opened.in_window(cx, |_, cx| {
        app.update(cx, |app, cx| {
            edit(app.store.as_mut().unwrap().host_mut(id).unwrap());
            app.hosts_edited(cx);
        })
    });
}

/// Waits for the card and lets its pause against stray clicks pass.
pub(crate) fn card_up(opened: &Opened, cx: &mut TestAppContext) {
    wait(opened, cx, "the card", |opened, cx| {
        opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window.try_find("request-allow").is_some()
        })
    });
    cx.executor()
        .advance_clock(GUARD + Duration::from_millis(50));
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| window.render_frame(cx));
}

pub(crate) fn click(opened: &Opened, cx: &mut TestAppContext, id: &'static str) {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| window.render_frame(cx));
}

pub(crate) fn label(opened: &Opened, cx: &mut TestAppContext, id: &'static str) -> Option<String> {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        Some(window.try_find(id)?.label().unwrap_or_default().to_string())
    })
}

/// A settings file brought from a Mac changes nothing on another system.
#[cfg(not(target_os = "macos"))]
#[gpui_kit::test]
fn only_macos_confirms_the_person(cx: &mut TestAppContext) {
    use boxfish_core::model::Environment;
    let server = TestServer::start(ServerOptions::default());
    let mut host = with_access(server_host("ag0", "Касса", &server), AgentAccess::Ask);
    host.set_environment(Environment::Production);
    let opened = crate::tests::open_with(cx, vec![host], |s| s.confirm_person = true);
    connect(&opened, cx, "ag0");
    log_in(&opened, cx, 0);
    let agent = Agent::join(&opened, cx);
    let call = agent.start("run_command", run("Касса", "echo-both"));
    card_up(&opened, cx);
    click(&opened, cx, "request-allow");
    assert!(agent.reply(&opened, cx, call).0);
}

#[gpui_kit::test]
fn a_request_is_answered_over_the_terminal(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let host = with_access(server_host("ag1", "Коробка", &server), AgentAccess::Ask);
    let opened = open(cx, vec![host]);
    connect(&opened, cx, "ag1");
    log_in(&opened, cx, 0);
    let agent = Agent::join(&opened, cx);
    let terminal = see(&opened, cx, 0, |tab| tab.terminal.clone());

    let call = agent.start("run_command", run("Коробка", "echo-both"));
    card_up(&opened, cx);
    assert_eq!(tabs(&opened, cx), (1, Some(0)));
    assert!(
        label(&opened, cx, "request-subject")
            .unwrap()
            .contains("echo-both")
    );
    assert!(!call.is_finished());
    opened.in_window(cx, |window, _| {
        let status = window.find("session-status").bounds();
        assert!(window.find("agent-card").bounds().bottom() <= status.top());
    });
    // The keyboard stays in the terminal: Enter there approves nothing.
    opened.in_window(cx, |window, cx| {
        assert!(terminal.focus_handle(cx).is_focused(window));
        window.press("enter", cx);
    });
    type_line(&opened, cx, "typing goes on");
    wait(&opened, cx, "the echo", |opened, cx| {
        screen(opened, cx, 0).contains("typing goes on")
    });
    assert!(!call.is_finished());

    click(&opened, cx, "request-deny");
    let (done, text) = agent.reply(&opened, cx, call);
    assert!(!done, "{text}");
    assert!(label(&opened, cx, "agent-card").is_none());

    let call = agent.start("run_command", run("Коробка", "echo-both"));
    card_up(&opened, cx);
    click(&opened, cx, "request-allow");
    let (done, text) = agent.reply(&opened, cx, call);
    assert!(done, "{text}");
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["exit_code"],
        3
    );
    // Answered by mouse, and the keyboard is still in the terminal.
    opened.in_window(cx, |window, cx| {
        assert!(terminal.focus_handle(cx).is_focused(window));
    });
    // The agent worked through the connection of the tab.
    assert_eq!(
        server
            .state
            .accepted
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );

    // Both decisions are on the page, the newest first.
    click(&opened, cx, "home");
    click(&opened, cx, "nav-agents");
    assert!(opened.read(cx, |app| app.view == View::Agents));
    assert!(label(&opened, cx, "agents-page").is_some());
    wait(&opened, cx, "the journal", |opened, cx| {
        label(opened, cx, "journal-1").is_some()
    });
    let newest = label(&opened, cx, "journal-0").unwrap();
    let older = label(&opened, cx, "journal-1").unwrap();
    assert!(newest.contains("echo-both"), "{newest}");
    assert_ne!(newest, older);

    // A host on the page leads to its settings.
    click(&opened, cx, "agent-host-ag1");
    assert!(opened.read(cx, |app| app.view == View::Hosts));
    assert_eq!(opened.selected(cx).as_deref(), Some("ag1"));
}

#[gpui_kit::test]
fn the_navigation_counts_what_waits(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let host = with_access(server_host("ag2", "Коробка", &server), AgentAccess::Ask);
    let opened = open(cx, vec![host]);
    assert_eq!(label(&opened, cx, "nav-agents").unwrap(), "Агенты");
    let agent = Agent::join(&opened, cx);
    let first = agent.start("run_command", run("Коробка", "echo-both"));
    card_up(&opened, cx);
    let second = agent.start("run_command", run("Коробка", "exit"));
    wait(&opened, cx, "the second request", |opened, cx| {
        label(opened, cx, "nav-agents").unwrap() == "Агенты, ждут ответа: 2"
    });

    // The card and the navigation fit a small window on every page.
    for (width, height) in [(1180., 740.), (720., 460.)] {
        cx.simulate_window_resize(opened.window.into(), size(px(width), px(height)));
        cx.run_until_parked();
        for page in ["nav-hosts", "nav-agents", "nav-settings"] {
            click(&opened, cx, page);
            opened.in_window(cx, |window, _| {
                let card = window.find("agent-card").bounds();
                let nav = window.find("nav-agents").bounds();
                let view = window.viewport_size();
                assert_eq!(view.width, px(width));
                assert!(card.left() >= nav.right(), "{page} {width}");
                assert!(card.right() <= view.width && card.bottom() <= view.height);
                assert!(card.top() >= px(40.), "{page} {width}");
            });
        }
    }

    // Hiding the host drops both at once.
    change(&opened, cx, "ag2", |host| {
        host.set_agent_access(AgentAccess::None)
    });
    for call in [first, second] {
        let (done, text) = agent.reply(&opened, cx, call);
        assert!(!done, "{text}");
    }
    assert_eq!(label(&opened, cx, "nav-agents").unwrap(), "Агенты");
    let (_, hosts) = agent.ask(&opened, cx, "list_hosts", json!({}));
    assert!(!hosts.contains("Коробка"), "{hosts}");
}

#[gpui_kit::test]
fn agents_follow_the_host_list(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let opened = open(
        cx,
        vec![with_access(
            server_host("ag3", "Коробка", &server),
            AgentAccess::Ask,
        )],
    );
    let agent = Agent::join(&opened, cx);
    let (_, hosts) = agent.ask(&opened, cx, "list_hosts", json!({}));
    assert!(hosts.contains("Коробка"), "{hosts}");

    change(&opened, cx, "ag3", |host| host.name = "Касса".into());
    let (_, hosts) = agent.ask(&opened, cx, "list_hosts", json!({}));
    assert!(hosts.contains("Касса") && !hosts.contains("Коробка"));

    // Deleted in the window with the usual question.
    opened.in_window(cx, |window, cx| {
        window.click("host-ag3", cx);
        window.press("delete", cx);
    });
    cx.run_until_parked();
    click(&opened, cx, "ok");
    let (_, hosts) = agent.ask(&opened, cx, "list_hosts", json!({}));
    assert!(!hosts.contains("Касса"), "{hosts}");
}

#[gpui_kit::test]
fn a_closed_terminal_is_not_shown_to_agents(cx: &mut TestAppContext) {
    let first = TestServer::start(ServerOptions::default());
    let second = TestServer::start(ServerOptions::default());
    let host = with_access(server_host("ag4", "Коробка", &first), AgentAccess::Allow);
    let opened = open(cx, vec![host]);
    let agent = Agent::join(&opened, cx);
    let seen = |opened: &Opened, cx: &mut TestAppContext| {
        agent.ask(opened, cx, "read_terminal", read("ag4"))
    };
    let (done, text) = seen(&opened, cx);
    assert!(!done && text.contains("No terminal is open"), "{text}");

    connect(&opened, cx, "ag4");
    log_in(&opened, cx, 0);
    type_line(&opened, cx, "first secret");
    wait(&opened, cx, "the echo", |opened, cx| {
        screen(opened, cx, 0).contains("first secret")
    });
    let (done, text) = seen(&opened, cx);
    assert!(done && text.contains("first secret"), "{text}");

    // The shell ends; its last screen stays for the person alone.
    type_line(&opened, cx, "exit 0");
    wait(&opened, cx, "the end", |opened, cx| {
        !see(opened, cx, 0, |tab| tab.is_live())
    });
    assert!(screen(&opened, cx, 0).contains("first secret"));
    let (done, text) = seen(&opened, cx);
    assert!(!done && !text.contains("first secret"), "{text}");

    // The same tab now goes to another server: nothing of the old one is
    // left in it, neither for the person nor for an agent.
    let port = second.port;
    change(&opened, cx, "ag4", |host| host.port = port);
    click(&opened, cx, "reconnect");
    log_in(&opened, cx, 0);
    assert_eq!(
        see(&opened, cx, 0, |tab| tab.linked.target()),
        format!("{USER}@127.0.0.1:{port}")
    );
    wait(&opened, cx, "the greeting", |opened, cx| {
        screen(opened, cx, 0).contains("ready")
    });
    let (done, text) = seen(&opened, cx);
    assert!(done && text.contains("ready"), "{text}");
    assert!(!text.contains("first secret"), "{text}");

    // An open tab left on an address the host no longer has.
    let back = first.port;
    change(&opened, cx, "ag4", |host| host.port = back);
    let (done, text) = seen(&opened, cx);
    assert!(!done && !text.contains("ready"), "{text}");

    // With a tab on each address the agent gets the right one.
    connect(&opened, cx, "ag4");
    type_password(&opened, cx, 1);
    type_line(&opened, cx, "right place");
    wait(&opened, cx, "the echo", |opened, cx| {
        screen(opened, cx, 1).contains("right place")
    });
    click(&opened, cx, "tab-0");
    let (done, text) = seen(&opened, cx);
    assert!(done && text.contains("right place"), "{text}");

    // Closed for good.
    click(&opened, cx, "tab-close-1");
    click(&opened, cx, "ok");
    assert_eq!(tabs(&opened, cx).0, 1);
    let (done, text) = seen(&opened, cx);
    assert!(!done && !text.contains("right place"), "{text}");
}

#[gpui_kit::test]
fn problems_are_told_in_russian(cx: &mut TestAppContext) {
    let opened = open(cx, Vec::new());
    let app = opened.app.clone();
    let shown = |cx: &mut TestAppContext, error: anyhow::Error| {
        app.update(cx, |app, cx| {
            app.report::<()>(Err(error), cx);
            app.problem.clone().unwrap().to_string()
        })
    };
    let io = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    let error = anyhow::Error::new(io).context("не удалось сохранить hosts.json");
    assert_eq!(
        shown(cx, error),
        "Не удалось сохранить hosts.json: нет доступа"
    );
    let error = anyhow::Error::msg("Platform secure storage failure")
        .context("не удалось сохранить пароль");
    assert_eq!(shown(cx, error), "Не удалось сохранить пароль");
}

#[gpui_kit::test]
fn the_card_stands_beside_the_pane_of_a_tab(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let host = with_access(server_host("ag5", "Коробка", &server), AgentAccess::Ask);
    let opened = open(cx, vec![host]);
    connect(&opened, cx, "ag5");
    log_in(&opened, cx, 0);
    click(&opened, cx, "pane-files");
    let agent = Agent::join(&opened, cx);
    let call = agent.start("run_command", run("Коробка", "echo-both"));
    card_up(&opened, cx);

    for (width, height) in [(1180., 740.), (720., 460.)] {
        opened.in_window(cx, |window, cx| {
            window.resize(size(px(width), px(height)));
            window.bounds_changed(cx);
            window.render_frame(cx);
        });
        cx.run_until_parked();
        for pane in ["pane-files", "pane-snippets"] {
            opened.in_window(cx, |window, cx| {
                window.render_frame(cx);
                let card = window.find("agent-card").bounds();
                let side = window.find("side-pane").bounds();
                assert!(card.left() >= px(0.), "{width}: {card:?}");
                assert!(
                    card.right() <= side.left(),
                    "{width}: {card:?} over {side:?}"
                );
                for id in ["pane-files", "pane-snippets"] {
                    let button = window.find(id).bounds();
                    assert!(button.bottom() <= card.top(), "{width}: {id} is covered");
                }
            });
            click(&opened, cx, "pane-snippets");
            if pane == "pane-snippets" {
                click(&opened, cx, "pane-files");
            }
        }
    }
    click(&opened, cx, "request-deny");
    agent.reply(&opened, cx, call);
}

/// Gives the agent an hour on the host its request is for.
fn lend_an_hour(opened: &Opened, cx: &mut TestAppContext, agent: &Agent, host: &str) {
    let call = agent.start("run_command", run(host, "echo-both"));
    card_up(opened, cx);
    click(opened, cx, "request-for-time");
    cx.executor()
        .advance_clock(GUARD + Duration::from_millis(50));
    cx.run_until_parked();
    click(opened, cx, "pass-hour");
    click(opened, cx, "pass-give");
    let (done, text) = agent.reply(opened, cx, call);
    assert!(done, "{text}");
}

#[gpui_kit::test]
fn a_temporary_permission_is_in_sight_everywhere(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let live = |id: &str, name: &str| {
        let mut host = server_host(id, name, &server);
        host.set_environment(Environment::Production);
        with_access(host, AgentAccess::Ask)
    };
    let opened = open(cx, vec![live("ag6", "Касса"), live("ag7", "Склад")]);
    connect(&opened, cx, "ag6");
    log_in(&opened, cx, 0);
    // The same server: its key is known by now.
    connect(&opened, cx, "ag7");
    type_password(&opened, cx, 1);
    let agent = Agent::join(&opened, cx);
    assert!(label(&opened, cx, "pass-strip-0").is_none());
    lend_an_hour(&opened, cx, &agent, "Касса");
    lend_an_hour(&opened, cx, &agent, "Склад");

    let two = |opened: &Opened, cx: &mut TestAppContext, place: &str| {
        for (id, host) in [("pass-strip-0", "Касса"), ("pass-strip-1", "Склад")] {
            let strip = label(opened, cx, id).unwrap_or_default();
            let said = format!("Проверочный агент делает всё без вопросов на {host}, осталось ");
            assert!(strip.starts_with(&said), "{place}: {strip}");
        }
        assert!(label(opened, cx, "pass-strip-2").is_none(), "{place}");
        opened.in_window(cx, |window, _| {
            let [first, second] = ["pass-strip-0", "pass-strip-1"].map(|id| {
                let strip = window.find(id).bounds();
                assert_eq!(strip.size.width, window.viewport_size().width, "{place}");
                strip
            });
            assert_eq!(first.bottom(), second.top(), "{place}");
            for (strip, button) in [(first, "pass-take-0"), (second, "pass-take-1")] {
                let button = window.find(button).bounds();
                assert!(button.right() <= strip.right(), "{place}: {button:?}");
                assert!(button.top() >= strip.top() && button.bottom() <= strip.bottom());
            }
        });
    };
    // Over the terminals, then over every page but the one with the list.
    two(&opened, cx, "the second tab");
    for (width, height) in [(1180., 740.), (720., 460.)] {
        cx.simulate_window_resize(opened.window.into(), size(px(width), px(height)));
        cx.run_until_parked();
        two(&opened, cx, "a tab");
        opened.in_window(cx, |window, _| {
            let status = window.find("session-status").bounds();
            assert!(status.bottom() <= window.viewport_size().height, "{width}");
        });
    }
    click(&opened, cx, "home");
    for page in [
        "nav-hosts",
        "nav-keys",
        "nav-snippets",
        "nav-tunnels",
        "nav-settings",
    ] {
        click(&opened, cx, page);
        two(&opened, cx, page);
    }
    assert_eq!(
        label(&opened, cx, "nav-agents").unwrap(),
        "Агенты, есть временное разрешение"
    );
    click(&opened, cx, "nav-agents");
    assert!(label(&opened, cx, "pass-strip-0").is_none());
    assert!(label(&opened, cx, "pass-row-1").is_some());

    // "Забрать" takes back one of them, and that one asks again.
    click(&opened, cx, "nav-hosts");
    click(&opened, cx, "pass-take-0");
    let left = label(&opened, cx, "pass-strip-0").unwrap();
    assert!(left.contains("Склад"), "{left}");
    assert!(label(&opened, cx, "pass-strip-1").is_none());
    let (done, text) = agent.ask(&opened, cx, "run_command", run("Склад", "echo-both"));
    assert!(done, "{text}");
    let call = agent.start("run_command", run("Касса", "echo-both"));
    card_up(&opened, cx);
    click(&opened, cx, "request-deny");
    agent.reply(&opened, cx, call);

    // A host edited in the list loses its permission at once.
    change(&opened, cx, "ag7", |host| host.user = "root".into());
    assert!(label(&opened, cx, "pass-strip-0").is_none());
    assert_eq!(label(&opened, cx, "nav-agents").unwrap(), "Агенты");
}

#[gpui_kit::test]
fn a_click_on_what_an_agent_did_leads_to_its_line(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let host = with_access(server_host("ag8", "Стенд", &server), AgentAccess::Allow);
    let opened = open(cx, vec![host]);
    cx.update(|cx| cx.set_app_identity("test", "test"));
    connect(&opened, cx, "ag8");
    log_in(&opened, cx, 0);
    let agent = Agent::join(&opened, cx);
    let lines = |opened: &Opened, cx: &mut TestAppContext| {
        let agents = opened.read(cx, |app| app.agents.clone());
        agents.read_with(cx, |agents, _| agents.journal().count())
    };
    for command in ["echo-both", "cat /etc/os-release"] {
        let before = lines(&opened, cx);
        agent.ask(&opened, cx, "run_command", run("Стенд", command));
        wait(&opened, cx, "the line", |opened, cx| {
            lines(opened, cx) > before
        });
    }
    cx.executor().advance_clock(Duration::from_secs(11));
    cx.run_until_parked();
    let out = cx.delivered_system_notifications();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].title, "Действий без вопроса: 2, ошибок: 1");

    // From a tab to the page, and there to the one that failed.
    assert_eq!(opened.read(cx, |app| app.current), Some(0));
    cx.simulate_system_notification_response(gpui_kit::SystemNotificationResponse {
        tag: out[0].tag.clone(),
        action_id: None,
    });
    cx.run_until_parked();
    assert!(opened.in_window(cx, |window, _| window.is_window_active()));
    assert_eq!(opened.read(cx, |app| app.current), None);
    assert!(opened.read(cx, |app| app.view == View::Agents));
    let command = label(&opened, cx, "journal-command").unwrap();
    assert_eq!(command, "echo-both");

    // One that an earlier Boxfish left leads to the page.
    click(&opened, cx, "nav-hosts");
    cx.simulate_system_notification_response(gpui_kit::SystemNotificationResponse {
        tag: "agent-acted-1".into(),
        action_id: None,
    });
    cx.run_until_parked();
    assert!(opened.read(cx, |app| app.view == View::Agents));

    // Switched off in the settings.
    click(&opened, cx, "nav-settings");
    click(&opened, cx, "section-agents");
    click(&opened, cx, "agent-action-notifications");
    assert!(cx.delivered_system_notifications().is_empty());
    let saved = opened.saved(cx, "settings.json");
    assert!(saved.contains("\"agent_action_notifications\": false"));
    assert!(saved.contains("\"agent_notifications\": true"));
    agent.ask(&opened, cx, "run_command", run("Стенд", "echo-both"));
    cx.executor().advance_clock(Duration::from_secs(11));
    cx.run_until_parked();
    assert!(cx.delivered_system_notifications().is_empty());
}
