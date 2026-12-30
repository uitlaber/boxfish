//! UI tests of the containers, against the invented Docker of the SSH server
//! inside the test process.

use crate::{
    docker::{DockerPanel, Problem},
    docker_log::{ContainerLog, ROWS},
    session_tests::{
        common::{ServerOptions, TestServer, docker::Mode},
        connect, log_in, see, server_host, tab, type_password, wait,
    },
    tests::{Opened, open},
    tools_tests::{box_id, click, dialog_open, press, shown},
};
use boxfish_core::{model::Environment, ssh::DockerError};
use gpui_kit::{
    Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, WindowVisibility, point, px,
    test::TestWindowExt as _,
};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

const FIND: &str = if cfg!(target_os = "macos") {
    "cmd-f"
} else {
    "ctrl-shift-f"
};

pub(crate) fn docker_server() -> TestServer {
    let server = TestServer::start(ServerOptions::default());
    server.state.docker.lock().unwrap().demo();
    server
}

pub(crate) fn id_of(server: &TestServer, name: &str) -> String {
    server.state.docker.lock().unwrap().get(name).id.clone()
}

fn say(server: &TestServer, name: &str, text: &str) {
    server.state.docker.lock().unwrap().say(name, text);
}

fn followers(server: &TestServer) -> usize {
    server.state.docker.lock().unwrap().followers
}

fn listed(server: &TestServer) -> usize {
    server.state.docker.lock().unwrap().listed
}

/// The actions Docker was told to do.
pub(crate) fn done(server: &TestServer) -> Vec<String> {
    let docker = server.state.docker.lock().unwrap();
    let verbs = ["docker start ", "docker stop ", "docker restart "];
    docker
        .commands
        .iter()
        .filter(|c| verbs.iter().any(|verb| c.starts_with(verb)))
        .cloned()
        .collect()
}

fn label(opened: &Opened, cx: &mut TestAppContext, id: &str) -> String {
    let id = gpui_kit::SharedString::from(id.to_string());
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.find(id).label().unwrap_or_default().to_string()
    })
}

pub(crate) fn wait_shown(opened: &Opened, cx: &mut TestAppContext, id: &str) {
    wait(opened, cx, id, |opened, cx| shown(opened, cx, id));
}

fn wait_label(opened: &Opened, cx: &mut TestAppContext, id: &str, wanted: &str) {
    wait(opened, cx, wanted, |opened, cx| {
        shown(opened, cx, id) && label(opened, cx, id) == wanted
    });
}

/// A connected tab with the containers open.
fn with_docker(cx: &mut TestAppContext, server: &TestServer, production: bool) -> Opened {
    let mut host = server_host(&box_id(), "web", server);
    if production {
        host.set_environment(Environment::Production);
    }
    let opened = open(cx, vec![host]);
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    click(&opened, cx, "pane-docker");
    opened
}

fn log(opened: &Opened, cx: &mut TestAppContext) -> Entity<ContainerLog> {
    see(opened, cx, 0, |tab| tab.side.container.clone()).expect("a log is open")
}

fn screen(opened: &Opened, cx: &mut TestAppContext) -> String {
    log(opened, cx).read_with(cx, |log, cx| log.screen(cx))
}

fn wait_text(opened: &Opened, cx: &mut TestAppContext, text: &str) {
    wait(opened, cx, text, |opened, cx| {
        screen(opened, cx).contains(text)
    });
}

pub(crate) fn open_log(opened: &Opened, cx: &mut TestAppContext, name: &str) {
    let row = format!("container-{name}");
    wait_shown(opened, cx, &row);
    click(opened, cx, &row);
}

#[gpui_kit::test]
fn containers_are_listed_and_a_log_takes_the_terminals_place(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_docker(cx, &server, false);
    wait_label(&opened, cx, "docker-count", "3 из 5 работают");
    assert_eq!(label(&opened, cx, "container-shop-web"), "shop-web");
    assert_eq!(
        label(&opened, cx, "container-shop-worker"),
        "shop-worker, перезапускается"
    );
    assert_eq!(
        label(&opened, cx, "container-old-report"),
        "old-report, остановлен"
    );

    open_log(&opened, cx, "shop-web");
    wait_text(&opened, cx, "favicon");
    assert!(!shown(&opened, cx, "terminal"));
    assert_eq!(label(&opened, cx, "container-state"), "работает 3 дня");
    wait_label(&opened, cx, "docker-status", "Новые строки появляются сами");
    say(&server, "shop-web", "GET /live 200");
    wait_text(&opened, cx, "GET /live 200");
    assert_eq!(followers(&server), 1);

    // Another container: the first log ends on the server.
    open_log(&opened, cx, "shop-worker");
    wait_text(&opened, cx, "cannot connect to redis");
    assert_eq!(
        label(&opened, cx, "container-state"),
        "перезапускается, код 1"
    );

    click(&opened, cx, "container-close");
    assert!(shown(&opened, cx, "terminal"));
    wait(&opened, cx, "docker logs to end", |_, _| {
        followers(&server) == 0
    });
}

#[gpui_kit::test]
fn stop_and_restart_ask_and_start_does_not(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_docker(cx, &server, false);
    open_log(&opened, cx, "shop-web");
    let id = id_of(&server, "shop-web");
    for (button, verb) in [("docker-stop", "stop"), ("docker-restart", "restart")] {
        wait_shown(&opened, cx, button);
        click(&opened, cx, button);
        assert!(dialog_open(&opened, cx), "{verb}");
        assert_eq!(
            label(&opened, cx, "docker-confirm-command"),
            format!("docker {verb} {id}")
        );
        press(&opened, cx, "escape");
        wait(&opened, cx, "the question to go", |opened, cx| {
            !dialog_open(opened, cx)
        });
    }
    assert!(done(&server).is_empty());

    click(&opened, cx, "docker-stop");
    click(&opened, cx, "docker-confirm");
    wait_label(&opened, cx, "container-state", "остановлен");
    assert_eq!(done(&server), [format!("docker stop {id}")]);

    // Start goes at once.
    wait_shown(&opened, cx, "docker-start");
    click(&opened, cx, "docker-start");
    assert!(!dialog_open(&opened, cx));
    wait(&opened, cx, "the start", |_, _| {
        done(&server).contains(&format!("docker start {id}"))
    });
    // The log goes on without repeating itself.
    wait_shown(&opened, cx, "docker-stop");
    say(&server, "shop-web", "back again");
    wait_text(&opened, cx, "back again");
    assert_eq!(screen(&opened, cx).matches("favicon").count(), 1);
}

#[gpui_kit::test]
fn on_a_production_server_every_action_asks(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_docker(cx, &server, true);
    open_log(&opened, cx, "old-report");
    let id = id_of(&server, "old-report");
    wait_shown(&opened, cx, "docker-start");
    click(&opened, cx, "docker-start");
    assert!(dialog_open(&opened, cx));
    assert_eq!(
        label(&opened, cx, "docker-confirm-command"),
        format!("docker start {id}")
    );
    assert!(done(&server).is_empty());
    click(&opened, cx, "docker-confirm");
    wait(&opened, cx, "the start", |_, _| !done(&server).is_empty());
    for button in ["docker-restart", "docker-stop"] {
        wait_shown(&opened, cx, button);
        click(&opened, cx, button);
        assert!(dialog_open(&opened, cx), "{button}");
        press(&opened, cx, "escape");
        wait(&opened, cx, "the question to go", |opened, cx| {
            !dialog_open(opened, cx)
        });
    }
    assert_eq!(done(&server).len(), 1);
}

#[gpui_kit::test]
fn a_failed_action_shows_what_docker_said(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_docker(cx, &server, false);
    open_log(&opened, cx, "old-report");
    server.state.docker.lock().unwrap().fail_action =
        Some("Error response from daemon: port is already allocated".into());
    wait_shown(&opened, cx, "docker-start");
    click(&opened, cx, "docker-start");
    wait_label(
        &opened,
        cx,
        "docker-action-error",
        "Не удалось запустить «old-report»: Error response from daemon: port is already allocated",
    );
    click(&opened, cx, "docker-error-close");
    assert!(!shown(&opened, cx, "docker-action-error"));
}

#[gpui_kit::test]
fn every_state_of_docker_has_its_words(cx: &mut TestAppContext) {
    let server = docker_server();
    server.state.docker.lock().unwrap().mode = Mode::Missing;
    let opened = with_docker(cx, &server, false);
    wait_shown(&opened, cx, "docker-missing");
    for (mode, id, error) in [
        (Mode::Denied, "docker-denied", DockerError::Denied),
        (Mode::Down, "docker-down", DockerError::Down),
    ] {
        server.state.docker.lock().unwrap().mode = mode;
        click(&opened, cx, "docker-again");
        wait_shown(&opened, cx, id);
        let found = see(&opened, cx, 0, |tab| tab.side.docker.clone()).unwrap();
        found.read_with(cx, |panel, _| {
            assert_eq!(panel.problem(), Some(&Problem::Docker(error)));
            assert!(panel.list().is_none());
        });
    }
    assert!(label(&opened, cx, "docker-down").contains("systemctl start docker"));
    {
        let mut docker = server.state.docker.lock().unwrap();
        docker.mode = Mode::Ok;
        docker.containers.clear();
    }
    click(&opened, cx, "docker-again");
    wait_shown(&opened, cx, "docker-empty");
    assert!(!shown(&opened, cx, "docker-count"));
}

/// Counts what the panels made from now on take from the server: the list of a
/// look and then its numbers.
fn answers(cx: &mut TestAppContext) -> Rc<Cell<usize>> {
    let answers = Rc::new(Cell::new(0));
    let count = answers.clone();
    cx.update(|cx| {
        cx.observe_new(move |_: &mut DockerPanel, _, cx| {
            let count = count.clone();
            cx.observe_self(move |_, _| count.set(count.get() + 1))
                .detach();
        })
        .detach();
    });
    answers
}

/// Lets fake time pass, in the steps the panel looks at its clock.
fn pass(cx: &mut TestAppContext, millis: u64) {
    for _ in 0..millis / 250 {
        cx.executor().advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
    }
}

/// Waits for the look under way to end. The fake clock stands still, so however
/// late the server answers, the panel counts none of it as time the look took.
fn finish_look(cx: &mut TestAppContext, answers: &Cell<usize>, before: usize) {
    let deadline = Instant::now() + Duration::from_secs(20);
    // The list and the numbers.
    while answers.get() < before + 2 {
        assert!(Instant::now() < deadline, "no look came to an end");
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
    }
}

/// Lets `millis` of fake time pass and expects the list not to be asked for. A
/// question sent meanwhile gets real time to reach the server.
fn asks_nothing(cx: &mut TestAppContext, server: &TestServer, millis: u64) {
    let before = listed(server);
    pass(cx, millis);
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(10));
        cx.run_until_parked();
    }
    assert_eq!(listed(server), before);
}

#[gpui_kit::test]
fn a_hidden_panel_asks_nothing(cx: &mut TestAppContext) {
    let server = docker_server();
    let answers = answers(cx);
    let opened = with_docker(cx, &server, false);
    finish_look(cx, &answers, 0);
    // About every five seconds while it is watched.
    for _ in 0..4 {
        let (asked, before) = (listed(&server), answers.get());
        asks_nothing(cx, &server, 4500);
        pass(cx, 1500);
        finish_look(cx, &answers, before);
        assert_eq!(listed(&server), asked + 1);
    }

    // The panel closed.
    click(&opened, cx, "pane-docker");
    asks_nothing(cx, &server, 30_000);
    // Open again: at once.
    let (asked, before) = (listed(&server), answers.get());
    click(&opened, cx, "pane-docker");
    pass(cx, 500);
    finish_look(cx, &answers, before);
    assert_eq!(listed(&server), asked + 1);

    // Another screen of the window.
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.show_tab(None, window, cx));
    });
    asks_nothing(cx, &server, 30_000);
}

/// Lets a look that may be under way end, when it cannot be told whether there
/// is one: until nothing has come from the server for a while.
fn settle(cx: &mut TestAppContext, server: &TestServer, answers: &Cell<usize>) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let seen = || (listed(server), answers.get());
    let (mut last, mut since) = (seen(), Instant::now());
    while since.elapsed() < Duration::from_millis(500) {
        assert!(Instant::now() < deadline, "the looks never stopped");
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
        if seen() != last {
            (last, since) = (seen(), Instant::now());
        }
    }
}

fn set_visible(opened: &Opened, cx: &mut TestAppContext, visible: bool) {
    let visibility = match visible {
        true => WindowVisibility::Visible,
        false => WindowVisibility::Hidden,
    };
    cx.simulate_window_visibility_change(opened.window.into(), visibility);
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_window_off_the_screen_asks_nothing_and_looks_at_once_on_return(cx: &mut TestAppContext) {
    let server = docker_server();
    let answers = answers(cx);
    let opened = with_docker(cx, &server, false);
    finish_look(cx, &answers, 0);
    set_visible(&opened, cx, false);
    asks_nothing(cx, &server, 30_000);

    let (asked, before) = (listed(&server), answers.get());
    set_visible(&opened, cx, true);
    pass(cx, 1000);
    finish_look(cx, &answers, before);
    assert_eq!(listed(&server), asked + 1);
}

#[gpui_kit::test]
fn a_log_waiting_for_its_container_keeps_the_list_coming(cx: &mut TestAppContext) {
    let server = docker_server();
    let answers = answers(cx);
    let opened = with_docker(cx, &server, false);
    open_log(&opened, cx, "shop-web");
    wait_text(&opened, cx, "favicon");

    // A followed log needs no list.
    set_visible(&opened, cx, false);
    settle(cx, &server, &answers);
    asks_nothing(cx, &server, 30_000);
    say(&server, "shop-web", "written while hidden");
    wait_text(&opened, cx, "written while hidden");

    // It stops, then runs again, all behind the window.
    server
        .state
        .docker
        .lock()
        .unwrap()
        .set_state("shop-web", "exited", "Exited (0) 1 second ago");
    wait(&opened, cx, "the stop to be listed", |opened, cx| {
        label(opened, cx, "container-state") == "остановлен"
    });
    server
        .state
        .docker
        .lock()
        .unwrap()
        .set_state("shop-web", "running", "Up 1 second");
    say(&server, "shop-web", "after the restart");
    wait_text(&opened, cx, "after the restart");
    // Followed again: nothing more is asked.
    settle(cx, &server, &answers);
    asks_nothing(cx, &server, 30_000);
}

#[gpui_kit::test]
fn a_lost_connection_is_told_and_the_log_goes_on(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_docker(cx, &server, false);
    open_log(&opened, cx, "shop-web");
    wait_text(&opened, cx, "favicon");
    server.state.kill_connections();
    wait_shown(&opened, cx, "docker-lost");
    wait_label(&opened, cx, "docker-status", "Нет связи с сервером");
    say(&server, "shop-web", "written meanwhile");
    // The tab comes back by itself; no password is kept here.
    type_password(&opened, cx, 0);
    wait_text(&opened, cx, "written meanwhile");
    wait_shown(&opened, cx, "container-shop-web");
    let text = screen(&opened, cx);
    assert_eq!(text.matches("favicon").count(), 1, "{text}");
    assert_eq!(text.matches("written meanwhile").count(), 1, "{text}");
    assert!(text.contains("перерыва в связи"), "{text}");
}

#[gpui_kit::test]
fn a_removed_container_is_told(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_docker(cx, &server, false);
    open_log(&opened, cx, "shop-web");
    wait_text(&opened, cx, "favicon");
    server.state.docker.lock().unwrap().remove("shop-web");
    wait_label(
        &opened,
        cx,
        "docker-status",
        "Контейнера больше нет. Выбери другой в списке.",
    );
    wait(&opened, cx, "the buttons to go", |opened, cx| {
        !shown(opened, cx, "docker-stop")
    });
    let text = screen(&opened, cx);
    assert!(!text.contains("No such container"), "{text}");
}

#[gpui_kit::test]
fn a_log_commands_nothing_and_keeps_a_limit(cx: &mut TestAppContext) {
    let server = docker_server();
    say(
        &server,
        "shop-web",
        "a\x1b]52;c;aGk=\x07b \x1b[2J\x1b[H\x1b]0;title\x07\u{9b}3J end",
    );
    let opened = with_docker(cx, &server, false);
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("mine".into()));
    open_log(&opened, cx, "shop-web");
    wait_text(&opened, cx, "ab 3J end");
    // Nothing was cleared and nothing took the clipboard.
    assert!(screen(&opened, cx).contains("favicon"));
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("mine".into())
    );

    for n in 0..3 * ROWS {
        say(&server, "shop-web", &format!("flood {n}"));
    }
    wait_text(&opened, cx, &format!("flood {}", 3 * ROWS - 1));
    let view = log(&opened, cx).read_with(cx, |log, _| log.view().clone());
    let kept = view.read_with(cx, |view, _| {
        view.with_terminal(|terminal| terminal.history_size())
    });
    assert!(kept <= ROWS, "{kept}");
}

#[gpui_kit::test]
fn a_log_is_searched_and_stands_still_when_scrolled_up(cx: &mut TestAppContext) {
    let server = docker_server();
    for n in 0..200 {
        say(&server, "shop-web", &format!("order {n}"));
    }
    let opened = with_docker(cx, &server, false);
    open_log(&opened, cx, "shop-web");
    wait_text(&opened, cx, "order 199");

    press(&opened, cx, FIND);
    wait_shown(&opened, cx, "search-count");
    opened.in_window(cx, |window, cx| window.input("favicon", cx));
    cx.run_until_parked();
    wait_text(&opened, cx, "favicon");
    press(&opened, cx, "escape");
    assert!(!shown(&opened, cx, "search-count"));

    let view = log(&opened, cx).read_with(cx, |log, _| log.view().clone());
    view.update(cx, |view, cx| view.scroll_lines(1000, cx));
    say(&server, "shop-web", "newest");
    wait(&opened, cx, "the new line to be counted", |opened, cx| {
        log(opened, cx).read_with(cx, |log, _| log.unseen() == 1)
    });
    assert!(!screen(&opened, cx).contains("newest"));
    click(&opened, cx, "docker-unseen");
    wait_text(&opened, cx, "newest");
}

#[gpui_kit::test]
fn selected_lines_go_to_an_agent_with_secrets_hidden(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_docker(cx, &server, false);
    open_log(&opened, cx, "shop-web");
    wait_text(&opened, cx, "favicon");
    say(&server, "shop-web", "login password=invented-secret");
    wait_text(&opened, cx, "invented-secret");

    let area = opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.find("docker-log-text").bounds()
    });
    let mut visual = VisualTestContext::from_window(opened.window.into(), cx);
    let from = area.origin + point(px(2.), px(2.));
    let to = area.bottom_right() - point(px(20.), px(20.));
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    wait_shown(&opened, cx, "docker-ask");
    click(&opened, cx, "docker-ask");
    let asked = label(&opened, cx, "ask-text");
    assert!(asked.contains("login password="), "{asked}");
    assert!(!asked.contains("invented-secret"), "{asked}");
}

#[gpui_kit::test]
fn closing_the_tab_ends_docker_logs(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_docker(cx, &server, false);
    open_log(&opened, cx, "shop-web");
    wait_text(&opened, cx, "favicon");
    assert_eq!(followers(&server), 1);
    let tab = tab(&opened, cx, 0);
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.remove_tab(&tab, window, cx));
    });
    drop(tab);
    wait(&opened, cx, "docker logs to end", |_, _| {
        followers(&server) == 0
    });
}
