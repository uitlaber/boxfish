//! UI tests of the Dock: the number on the icon and the menu with hosts. The
//! test platform has no Dock, so they read what the window put there.

use crate::{
    agents_tests::{Agent, card_up, change, click, run, with_access},
    dock::{NewConnection, OpenRecent},
    recent::{menu_title, recent_hosts},
    session_tests::{
        common::{ServerOptions, TestServer},
        server_host, tabs, wait,
    },
    tests::{Opened, host, open},
};
use boxfish_core::model::{AgentAccess, Environment, Host};
use gpui_kit::{Action, TestAppContext, VisualTestContext, test::TestWindowExt as _};

/// A host connected to at this time. Nothing listens on the address.
fn used(id: &str, name: &str, at: i64) -> Host {
    let mut host = host(id, name, "127.0.0.1", "");
    host.port = 1;
    host.last_used = Some(at);
    host
}

fn menu(opened: &Opened, cx: &mut TestAppContext) -> Vec<String> {
    opened.read(cx, |app| {
        let hosts = app.dock.hosts.as_ref().expect("the menu is set");
        hosts.iter().map(|(_, title)| title.clone()).collect()
    })
}

fn badge(opened: &Opened, cx: &mut TestAppContext) -> Option<String> {
    opened.read(cx, |app| app.dock.badge.clone())
}

/// Picks an item of the menu, as macOS does while the window is elsewhere.
fn pick(opened: &Opened, cx: &mut TestAppContext, action: impl Action) {
    VisualTestContext::from_window(opened.window.into(), cx).deactivate_window();
    opened.in_window(cx, |window, cx| {
        window.dispatch_action(Box::new(action), cx)
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| window.render_frame(cx));
}

#[test]
fn the_latest_hosts_come_first() {
    let mut hosts: Vec<Host> = (1..=7)
        .map(|at| used(&at.to_string(), &format!("h{at}"), at))
        .collect();
    hosts[2].last_used = Some(100);
    hosts[6].address = " ".into();
    hosts.push(host("never", "Ни разу", "192.0.2.1", ""));
    let names: Vec<&str> = recent_hosts(&hosts)
        .iter()
        .map(|host| host.name.as_str())
        .collect();
    assert_eq!(names, ["h3", "h6", "h5", "h4", "h2"]);
}

#[test]
fn production_is_said_in_words() {
    let mut shop = used("shop", "Магазин", 1);
    assert_eq!(menu_title(&shop), "Магазин");
    shop.environment = Environment::Production;
    assert_eq!(menu_title(&shop), "Магазин — боевой");
}

#[gpui_kit::test]
fn the_menu_follows_the_hosts(cx: &mut TestAppContext) {
    let opened = open(cx, vec![used("a", "Старый", 1), used("b", "Новый", 2)]);
    assert_eq!(menu(&opened, cx), ["Новый", "Старый"]);

    change(&opened, cx, "a", |host| {
        host.name = "Касса".into();
        host.environment = Environment::Production;
    });
    change(&opened, cx, "a", |host| host.last_used = Some(3));
    assert_eq!(menu(&opened, cx), ["Касса — боевой", "Новый"]);

    opened.in_window(cx, |window, cx| {
        window.click("host-b", cx);
        window.press("delete", cx);
    });
    cx.run_until_parked();
    click(&opened, cx, "ok");
    assert_eq!(menu(&opened, cx), ["Касса — боевой"]);
}

#[gpui_kit::test]
fn a_host_of_the_menu_opens_in_a_tab(cx: &mut TestAppContext) {
    let opened = open(cx, vec![used("a", "Коробка", 1)]);
    pick(&opened, cx, OpenRecent("gone".into()));
    assert_eq!(tabs(&opened, cx), (0, None));

    pick(&opened, cx, OpenRecent("a".into()));
    assert_eq!(tabs(&opened, cx), (1, Some(0)));
    assert!(opened.in_window(cx, |window, _| window.is_window_active()));
}

#[gpui_kit::test]
fn a_new_connection_from_the_menu_is_the_quick_row(cx: &mut TestAppContext) {
    let opened = open(cx, vec![used("a", "Коробка", 1)]);
    pick(&opened, cx, NewConnection);
    assert!(opened.in_window(cx, |window, _| window.try_find("switcher").is_some()));
    assert!(opened.in_window(cx, |window, _| window.is_window_active()));
}

#[gpui_kit::test]
fn the_icon_counts_what_waits(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let host = with_access(server_host("dk", "Коробка", &server), AgentAccess::Ask);
    let opened = open(cx, vec![host]);
    assert_eq!(badge(&opened, cx), None);
    let count = |opened: &Opened, cx: &mut TestAppContext, expected: Option<&str>| {
        wait(opened, cx, "the number", |opened, cx| {
            badge(opened, cx).as_deref() == expected
        });
    };

    let agent = Agent::join(&opened, cx);
    let first = agent.start("run_command", run("Коробка", "echo-both"));
    count(&opened, cx, Some("1"));
    let _second = agent.start("run_command", run("Коробка", "exit"));
    count(&opened, cx, Some("2"));

    // Answered, then the agent leaves with the other one unanswered.
    card_up(&opened, cx);
    click(&opened, cx, "request-deny");
    count(&opened, cx, Some("1"));
    let (done, text) = agent.reply(&opened, cx, first);
    assert!(!done, "{text}");
    drop(agent);
    count(&opened, cx, None);
}

#[gpui_kit::test]
fn the_icon_keeps_still_without_notifications(cx: &mut TestAppContext) {
    let opened = open(cx, Vec::new());
    assert!(opened.read(cx, |app| app.wants_jump()));
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            app.change_settings(|settings| settings.agent_notifications = false, window, cx)
        })
    });
    assert!(!opened.read(cx, |app| app.wants_jump()));
}
