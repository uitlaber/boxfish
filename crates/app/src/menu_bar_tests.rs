//! UI tests of the icon in the menu bar and of a window that hides instead of
//! closing. The test platform has no menu bar: the tests say the icon is there
//! and read what the menu would hold.

#[cfg(target_os = "macos")]
use crate::mac::{Away, Quit};
#[cfg(windows)]
use crate::tray::{Away, Quit};
use crate::{
    agents_tests::{Agent, card_up, change, click, run, with_access},
    menu_bar::Entry,
    recent::{NewConnection, menu_title},
    session::Phase,
    session_tests::{
        common::{ServerOptions, TestServer},
        connect, log_in, see, server_host, tabs, type_password, wait,
    },
    tests::{Opened, host, open},
    tools_tests::{add_tunnel, box_id, dialog_open, echoes, files_server, shown, state, working},
};
use boxfish_core::model::{AgentAccess, Environment, Host};
use boxfish_tools::TunnelState;
use gpui_kit::{Action, TestAppContext, VisualTestContext, test::TestWindowExt as _};
#[cfg(target_os = "macos")]
use std::time::Duration;

fn open_with_icon(cx: &mut TestAppContext, hosts: Vec<Host>) -> Opened {
    let opened = open(cx, hosts);
    cx.update(|cx| cx.set_app_identity("test", "test"));
    let app = opened.app.clone();
    app.update(cx, |app, _| app.menu_bar.present = true);
    opened.in_window(cx, |window, _| window.activate_window());
    cx.run_until_parked();
    opened
}

/// The items as a person reads them; `✓` is a check mark, `·` a heading.
fn menu(opened: &Opened, cx: &mut TestAppContext) -> Vec<String> {
    opened.read(cx, |app| {
        let entries = app.menu_bar.entries.iter();
        entries
            .map(|entry| match entry {
                Entry::Line => "-".to_string(),
                Entry::Item { title, pick, .. } if pick.is_none() => format!("· {title}"),
                Entry::Item { title, checked, .. } if *checked => format!("✓ {title}"),
                Entry::Item { title, .. } => title.clone(),
            })
            .collect()
    })
}

const END: [&str; 4] = [
    "Новое подключение…",
    "Открыть Boxfish",
    "-",
    "Завершить Boxfish",
];

fn with_end(items: &[&str]) -> Vec<String> {
    items.iter().chain(&END).map(|s| s.to_string()).collect()
}

fn send(opened: &Opened, cx: &mut TestAppContext, action: &dyn Action) {
    cx.update(|cx| cx.dispatch_action(action));
    cx.run_until_parked();
    if cx.windows().contains(&opened.window.into()) {
        opened.in_window(cx, |window, cx| window.render_frame(cx));
    }
}

/// Picks the item that starts with this title.
fn pick(opened: &Opened, cx: &mut TestAppContext, wanted: &str) {
    let action = opened.read(cx, |app| {
        app.menu_bar.entries.iter().find_map(|entry| match entry {
            Entry::Item { title, pick, .. } if title.starts_with(wanted) => pick.clone(),
            _ => None,
        })
    });
    send(opened, cx, &*action.expect("the item is there").action());
}

/// Presses the close button. AppKit takes the focus from a hidden window; the
/// test platform has to be told.
fn close(opened: &Opened, cx: &mut TestAppContext) -> bool {
    let mut window = VisualTestContext::from_window(opened.window.into(), cx);
    let closed = window.simulate_close();
    if !closed {
        window.deactivate_window();
    }
    cx.run_until_parked();
    closed
}

fn hidden(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| cx.has_global::<Away>())
}

fn active(opened: &Opened, cx: &mut TestAppContext) -> bool {
    opened.in_window(cx, |window, _| window.is_window_active())
}

#[gpui_kit::test]
fn the_menu_follows_hosts_and_tunnels(cx: &mut TestAppContext) {
    let opened = open_with_icon(cx, vec![host(&box_id(), "Касса", "127.0.0.1", "")]);
    assert_eq!(menu(&opened, cx), with_end(&[]));

    change(&opened, cx, &box_id(), |host| {
        host.last_used = Some(1);
        host.environment = Environment::Production;
    });
    let hosts = ["· Недавние хосты", "Касса — боевой", "-"];
    assert_eq!(menu(&opened, cx), with_end(&hosts));

    add_tunnel(&opened, cx, false);
    cx.run_until_parked();
    let both = [&["· Туннели", "База", "-"], &hosts[..]].concat();
    assert_eq!(menu(&opened, cx), with_end(&both));

    opened.app.clone().update(cx, |app, cx| {
        app.store.as_mut().unwrap().tunnels.clear();
        app.sync_tools(cx);
    });
    cx.run_until_parked();
    assert_eq!(menu(&opened, cx), with_end(&hosts));
}

#[gpui_kit::test]
fn another_language_reaches_the_menus_and_the_icon(cx: &mut TestAppContext) {
    use boxfish_lang::{Here, Language};
    let _here = Here::new(Language::Russian);
    let server = files_server();
    let mut host = with_access(server_host(&box_id(), "Shop", &server), AgentAccess::Ask);
    host.last_used = Some(1);
    host.set_environment(Environment::Production);
    let opened = open_with_icon(cx, vec![host]);
    let agent = Agent::join(&opened, cx);
    let _call = agent.start("run_command", run("Shop", "echo-both"));
    wait(&opened, cx, "the request", |opened, cx| {
        menu(opened, cx)[0] == "Запросы агентов: 1"
    });
    let name = |cx: &mut TestAppContext| opened.read(cx, |app| app.menu_bar.name.clone());
    // The menu of the Dock icon; other systems have none.
    #[cfg(target_os = "macos")]
    let dock = |cx: &mut TestAppContext| {
        opened.read(cx, |app| app.dock.hosts.as_ref().unwrap()[0].1.clone())
    };
    assert_eq!(name(cx), "Boxfish, запросы агентов: 1");
    #[cfg(target_os = "macos")]
    assert_eq!(dock(cx), "Shop — боевой");

    // The number of requests stays: only the words are new.
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.change_language("en", window, cx))
    });
    cx.run_until_parked();
    assert_eq!(name(cx), "Boxfish, agent requests: 1");
    #[cfg(target_os = "macos")]
    assert_eq!(dock(cx), "Shop — production");
    assert_eq!(
        menu(&opened, cx),
        [
            "Agent requests: 1",
            "-",
            "· Recent Hosts",
            "Shop — production",
            "-",
            "New Connection…",
            "Open Boxfish",
            "-",
            "Quit Boxfish",
        ]
    );
    send(&opened, cx, &NewConnection);
    assert!(shown(&opened, cx, "switcher"));
}

#[test]
fn long_names_are_cut_but_production_is_still_said() {
    let mut long = host("a", &"я".repeat(60), "192.0.2.1", "");
    long.environment = Environment::Production;
    let title = menu_title(&long);
    assert_eq!(title, format!("{}… — боевой", "я".repeat(39)));
    long.name = "я".repeat(40);
    assert_eq!(menu_title(&long), format!("{} — боевой", "я".repeat(40)));
}

#[gpui_kit::test]
fn the_close_button_hides_and_nothing_ends(cx: &mut TestAppContext) {
    let server = files_server();
    let host = with_access(server_host(&box_id(), "Коробка", &server), AgentAccess::Ask);
    let opened = open_with_icon(cx, vec![host]);
    let port = add_tunnel(&opened, cx, true);
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    working(&opened, cx);
    let agent = Agent::join(&opened, cx);

    assert!(!close(&opened, cx));
    assert!(hidden(cx) && !active(&opened, cx) && !dialog_open(&opened, cx));
    assert!(see(&opened, cx, 0, |tab| matches!(tab.phase, Phase::Live)));
    assert!(echoes(port));
    assert!(menu(&opened, cx).contains(&"✓ База".to_string()));

    // An agent asks: the system tells, the menu counts and hides the command.
    let call = agent.start("run_command", run("Коробка", "echo-both"));
    wait(&opened, cx, "the request", |opened, cx| {
        menu(opened, cx)[0] == "Запросы агентов: 1"
    });
    assert!(!menu(&opened, cx).concat().contains("echo-both"));
    let asked = cx.delivered_system_notifications().into_iter();
    assert_eq!(asked.filter(|n| n.tag == "agent-request").count(), 1);
    assert!(hidden(cx));

    // Its item brings the window with the card and answers nothing.
    pick(&opened, cx, "Запросы агентов");
    assert!(!hidden(cx) && active(&opened, cx));
    card_up(&opened, cx);
    assert!(!call.is_finished());
    click(&opened, cx, "request-allow");
    let (done, text) = agent.reply(&opened, cx, call);
    assert!(done, "{text}");
    assert_eq!(menu(&opened, cx)[0], "· Туннели");
    assert_eq!(tabs(&opened, cx), (1, Some(0)));
}

#[gpui_kit::test]
fn every_way_back_shows_the_window(cx: &mut TestAppContext) {
    let mut box_ = host("a", "Коробка", "127.0.0.1", "");
    (box_.port, box_.last_used) = (1, Some(1));
    let opened = open_with_icon(cx, vec![box_]);
    // The first is also what a click on the Dock icon sends.
    for item in ["Открыть Boxfish", "Новое подключение", "Коробка"] {
        assert!(!close(&opened, cx));
        assert!(hidden(cx) && !active(&opened, cx));
        pick(&opened, cx, item);
        assert!(!hidden(cx) && active(&opened, cx), "{item}");
    }
    assert_eq!(tabs(&opened, cx), (1, Some(0)));

    close(&opened, cx);
    send(&opened, cx, &NewConnection);
    assert!(!hidden(cx) && shown(&opened, cx, "switcher"));

    close(&opened, cx);
    cx.simulate_system_notification_response(gpui_kit::SystemNotificationResponse {
        tag: "agent-request".into(),
        action_id: None,
    });
    cx.run_until_parked();
    assert!(!hidden(cx) && active(&opened, cx));
}

/// macOS calls outside of any update, and an idle Boxfish makes none of its
/// own: the click must not wait for one.
#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn a_click_in_the_dock_shows_the_window_of_an_idle_boxfish(cx: &mut TestAppContext) {
    let opened = open_with_icon(cx, vec![host(&box_id(), "Касса", "127.0.0.1", "")]);
    assert!(!close(&opened, cx));
    crate::mac::reopen(&mut cx.app.borrow_mut());
    cx.run_until_parked();
    // Looked at without an update, which would do what is left undone.
    assert!(!cx.app.borrow().has_global::<Away>());
    assert!(active(&opened, cx));
}

/// The question comes from another thread, as it does from another process.
#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn a_second_start_shows_the_window_and_leaves(cx: &mut TestAppContext) {
    use crate::single::{Claim, mac::claim};
    let dir = tempfile::tempdir().unwrap();
    let Claim::First(only) = claim(dir.path()) else {
        panic!("nobody else has this folder");
    };
    let asked = crate::mac::hear(&only);
    let opened = open_with_icon(cx, Vec::new());
    opened.in_window(cx, |window, cx| crate::mac::answer(asked, window, cx));
    assert!(!close(&opened, cx) && hidden(cx));

    let folder = dir.path().to_path_buf();
    let second = std::thread::spawn(move || matches!(claim(&folder), Claim::Shown));
    wait(&opened, cx, "the window", active);
    assert!(!hidden(cx));
    assert!(second.join().unwrap());
}

#[gpui_kit::test]
fn a_tunnel_is_switched_from_the_menu(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = open_with_icon(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    let port = add_tunnel(&opened, cx, false);
    cx.run_until_parked();
    close(&opened, cx);

    // The window stays hidden until the server has a question.
    pick(&opened, cx, "База");
    assert_eq!(menu(&opened, cx)[1], "База — подключается…");
    wait(&opened, cx, "the window", active);
    assert!(!hidden(cx));
    assert!(see(&opened, cx, 0, |tab| tab.ask.is_some()));

    // Hidden again with the question on the screen: the next one is no less
    // needed, and the first is not lost.
    close(&opened, cx);
    assert!(see(&opened, cx, 0, |tab| tab.ask.is_some()));
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("trust-key", cx);
    });
    wait(&opened, cx, "the window", active);
    type_password(&opened, cx, 0);
    working(&opened, cx);
    assert!(echoes(port));
    assert_eq!(menu(&opened, cx)[1], "✓ База");

    // With a live connection there is nothing to ask.
    close(&opened, cx);
    pick(&opened, cx, "База");
    assert_eq!(state(&opened, cx), TunnelState::Off);
    assert_eq!(menu(&opened, cx)[1], "База");
    wait(&opened, cx, "the port to close", |_, _| !echoes(port));
    pick(&opened, cx, "База");
    working(&opened, cx);
    assert!(hidden(cx) && !active(&opened, cx));
}

#[gpui_kit::test]
fn a_failed_tunnel_says_so(cx: &mut TestAppContext) {
    let mut nowhere = host(&box_id(), "Коробка", "127.0.0.1", "");
    nowhere.port = 1;
    let opened = open_with_icon(cx, vec![nowhere]);
    add_tunnel(&opened, cx, false);
    cx.run_until_parked();
    close(&opened, cx);
    pick(&opened, cx, "База");
    wait(&opened, cx, "the error", |opened, cx| {
        menu(opened, cx)[1] == "База — ошибка"
    });
    assert!(hidden(cx));
}

#[gpui_kit::test]
fn leaving_from_a_hidden_window_asks_in_it(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let opened = open_with_icon(cx, vec![server_host("mb-quit", "Коробка", &server)]);
    connect(&opened, cx, "mb-quit");
    log_in(&opened, cx, 0);
    wait(&opened, cx, "the shell", |opened, cx| {
        see(opened, cx, 0, |tab| tab.is_live())
    });

    close(&opened, cx);
    send(&opened, cx, &Quit);
    assert!(dialog_open(&opened, cx) && active(&opened, cx) && !hidden(cx));
    click(&opened, cx, "cancel");
    assert!(see(&opened, cx, 0, |tab| tab.is_live()));

    close(&opened, cx);
    pick(&opened, cx, "Завершить Boxfish");
    assert!(active(&opened, cx) && !hidden(cx));
    wait(&opened, cx, "the question", dialog_open);
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    });
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
}

#[gpui_kit::test]
fn leaving_with_nothing_open_does_not_ask(cx: &mut TestAppContext) {
    let opened = open_with_icon(cx, Vec::new());
    close(&opened, cx);
    send(&opened, cx, &Quit);
    assert!(cx.windows().is_empty());
}

#[gpui_kit::test]
fn the_person_is_told_once(cx: &mut TestAppContext) {
    let opened = open_with_icon(cx, Vec::new());
    let told = |opened: &Opened, cx: &mut TestAppContext| opened.read(cx, |app| app.menu_bar.told);
    assert!(!told(&opened, cx));
    close(&opened, cx);
    assert!(told(&opened, cx));
    // On the disk at once: a new start reads it there.
    let file = std::fs::read_to_string(opened.dir.path().join("settings.json")).unwrap();
    assert!(file.contains("\"told_it_stays\": true"));

    // As after a restart, when only the file remembers.
    pick(&opened, cx, "Открыть Boxfish");
    opened
        .app
        .clone()
        .update(cx, |app, _| app.menu_bar.told = false);
    close(&opened, cx);
    assert!(hidden(cx) && !told(&opened, cx));
}

#[gpui_kit::test]
fn without_an_icon_closing_is_leaving(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let opened = open(cx, vec![server_host("mb-none", "Коробка", &server)]);
    connect(&opened, cx, "mb-none");
    log_in(&opened, cx, 0);
    wait(&opened, cx, "the shell", |opened, cx| {
        see(opened, cx, 0, |tab| tab.is_live())
    });
    assert!(!close(&opened, cx));
    assert!(dialog_open(&opened, cx) && !hidden(cx));

    let idle = open(cx, Vec::new());
    assert!(close(&idle, cx));
}

// Windows hides a full screen window as it is.
#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn full_screen_is_left_before_hiding(cx: &mut TestAppContext) {
    let opened = open_with_icon(cx, Vec::new());
    opened.in_window(cx, |window, _| window.toggle_fullscreen());
    assert!(opened.in_window(cx, |window, _| window.is_fullscreen()));
    close(&opened, cx);
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.run_until_parked();
    assert!(!opened.in_window(cx, |window, _| window.is_fullscreen()));
    assert!(hidden(cx) && opened.read(cx, |app| app.menu_bar.told));
}

/// The choice of the settings, which Windows alone offers.
#[cfg(windows)]
#[gpui_kit::test]
fn switched_off_the_close_button_leaves_and_the_icon_stays(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let opened = open_with_icon(cx, vec![server_host("mb-off", "Коробка", &server)]);
    assert!(opened.read(cx, |app| app.store.as_ref().unwrap().settings.keep_running));
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("nav-settings", cx);
        window.render_frame(cx);
        window.click("keep-running", cx);
    });
    cx.run_until_parked();
    let file = std::fs::read_to_string(opened.dir.path().join("settings.json")).unwrap();
    assert!(file.contains("\"keep_running\": false"));
    assert!(menu(&opened, cx).contains(&"Завершить Boxfish".to_string()));

    connect(&opened, cx, "mb-off");
    log_in(&opened, cx, 0);
    wait(&opened, cx, "the shell", |opened, cx| {
        see(opened, cx, 0, |tab| tab.is_live())
    });
    // As before there was an icon: it asks, and does not hide.
    assert!(!close(&opened, cx));
    assert!(dialog_open(&opened, cx) && !hidden(cx));
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    });
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
}

#[cfg(windows)]
#[gpui_kit::test]
fn the_word_about_a_hidden_window_is_the_one_of_windows(cx: &mut TestAppContext) {
    let opened = open_with_icon(cx, Vec::new());
    close(&opened, cx);
    let said = cx.delivered_system_notifications();
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].title, "Boxfish продолжает работать");
    assert_eq!(
        said[0].body,
        "Терминалы, туннели и агенты не прервались. Открыть окно или завершить программу можно \
         через значок у часов."
    );
    // Its click brings the window back.
    cx.simulate_system_notification_response(gpui_kit::SystemNotificationResponse {
        tag: said[0].tag.clone(),
        action_id: None,
    });
    cx.run_until_parked();
    assert!(!hidden(cx) && active(&opened, cx));
}
