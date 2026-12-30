//! UI tests of terminals inside containers, against the invented Docker of the
//! SSH server inside the test process.

use crate::{
    docker_tests::{docker_server, id_of, open_log, wait_shown},
    grid::Split,
    session_tests::{
        common::{TestServer, docker::Mode},
        connect, log_in, screen, see, server_host, tab, tabs, type_line, type_password, wait,
        wait_live,
    },
    tests::{Opened, open},
    tools_tests::{box_id, click, dialog_open, press, shown},
};
use boxfish_core::{
    model::Environment,
    ssh::{ContainerId, exec_command},
};
use gpui_kit::{SharedString, TestAppContext, px, size, test::TestWindowExt as _};
use std::sync::atomic::Ordering;

/// A connected tab of the host `web` with the log of `name` open.
fn with_log(cx: &mut TestAppContext, server: &TestServer, production: bool, name: &str) -> Opened {
    let mut host = server_host(&box_id(), "web", server);
    if production {
        host.set_environment(Environment::Production);
    }
    let opened = open(cx, vec![host]);
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    click(&opened, cx, "pane-docker");
    open_log(&opened, cx, name);
    wait_shown(&opened, cx, "container-terminal");
    opened
}

fn command(server: &TestServer, name: &str) -> String {
    exec_command(&ContainerId::new(&id_of(server, name)).unwrap())
}

/// The shells Docker was asked for.
fn entered(server: &TestServer) -> Vec<String> {
    let docker = server.state.docker.lock().unwrap();
    let execs = docker.commands.iter();
    execs
        .filter(|c| c.starts_with("docker exec "))
        .cloned()
        .collect()
}

fn typed(server: &TestServer) -> Vec<(String, String)> {
    server.state.docker.lock().unwrap().typed.clone()
}

fn label(opened: &Opened, cx: &mut TestAppContext, id: &str) -> String {
    let id = SharedString::from(id.to_string());
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.find(id).label().unwrap_or_default().to_string()
    })
}

fn wait_screen(opened: &Opened, cx: &mut TestAppContext, at: usize, text: &str) {
    wait(opened, cx, text, |opened, cx| {
        screen(opened, cx, at).contains(text)
    });
}

/// Waits for the bar under an ended shell to say `wanted`.
fn wait_ended(opened: &Opened, cx: &mut TestAppContext, wanted: &str) {
    wait(opened, cx, wanted, |opened, cx| {
        shown(opened, cx, "ended") && label(opened, cx, "ended") == wanted
    });
}

/// The container terminal in a tab of its own, with its prompt.
fn enter(opened: &Opened, cx: &mut TestAppContext) -> usize {
    click(opened, cx, "container-terminal");
    wait(opened, cx, "the second session", |opened, cx| {
        tabs(opened, cx).0 == 2
    });
    wait_live(opened, cx, 1);
    wait_screen(opened, cx, 1, ":/app#");
    1
}

#[gpui_kit::test]
fn a_tab_inside_a_container_uses_the_hosts_connection(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_log(cx, &server, false, "shop-web");
    let at = enter(&opened, cx);
    assert_eq!(entered(&server), [command(&server, "shop-web")]);
    // One connection, one sign-in.
    assert_eq!(server.state.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(label(&opened, cx, "tab-1"), "shop-web · web, подключён");
    // The files are the host's, so there are none here.
    assert!(!shown(&opened, cx, "pane-files"));
    assert!(shown(&opened, cx, "pane-docker") && shown(&opened, cx, "pane-snippets"));

    type_line(&opened, cx, "ls");
    wait_screen(&opened, cx, at, "package.json");

    // Agents and whatever looks for the host's terminal never get this one.
    let host = box_id();
    let seen = opened.read(cx, |app| app.tabs[1].entity_id());
    let found = opened.in_window(cx, |_, cx| {
        let app = opened.app.read(cx);
        let text = app.screen_for_agents(&host, cx).unwrap().text;
        (app.live_tab(&host, cx).unwrap().entity_id(), text)
    });
    assert_ne!(found.0, seen);
    assert!(!found.1.contains("package.json"), "{}", found.1);
}

/// `docker exec` may miss the size that comes while it starts.
#[gpui_kit::test]
fn the_size_is_told_again_once_the_shell_is_in(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_log(cx, &server, false, "shop-web");
    let at = enter(&opened, cx);
    let size = see(&opened, cx, at, |tab| tab.terminal.clone());
    let (cols, rows) = opened.in_window(cx, |_, cx| size.read(cx).size());
    assert_ne!((cols, rows), (80, 24));
    let (cols, rows) = (u32::from(cols), u32::from(rows));
    wait(&opened, cx, "the size again", |_, _| {
        let docker = server.state.docker.lock().unwrap();
        docker.resized.ends_with(&[(cols, rows - 1), (cols, rows)])
    });
}

#[gpui_kit::test]
fn the_menu_opens_beside_and_a_full_grid_has_no_room(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_log(cx, &server, false, "shop-web");
    // The arrow, then the second place: on the right.
    click(&opened, cx, "popup");
    press(&opened, cx, "down");
    press(&opened, cx, "down");
    press(&opened, cx, "enter");
    wait_live(&opened, cx, 1);
    wait_screen(&opened, cx, 1, ":/app#");
    opened.read(cx, |app| {
        let grid = app.grid_of(app.tabs[0].entity_id()).expect("a grid");
        assert_eq!(grid.len(), 2);
    });
    assert_eq!(label(&opened, cx, "tab-1"), "web, подключён, терминалов: 2");
    assert_eq!(
        label(&opened, cx, "tile-1"),
        "shop-web, контейнер на web, подключён"
    );

    // Below the host's terminal, and below the one in the container.
    for (at, name) in [(0, "shop-api"), (1, "shop-db")] {
        let app = opened.app.clone();
        opened.in_window(cx, |window, cx| {
            app.update(cx, |app, cx| app.show_tab(Some(at), window, cx));
        });
        let first = tab(&opened, cx, at);
        let id = ContainerId::new(&id_of(&server, name)).unwrap();
        let beside = first.entity_id();
        opened.in_window(cx, |window, cx| {
            first.update(cx, |tab, cx| {
                let place = crate::container::Place::Split(Split::Down, beside);
                tab.ask_enter(id, name.into(), place, window, cx)
            });
        });
        wait(&opened, cx, "one more pane", |opened, cx| {
            tabs(opened, cx).0 == 3 + at
        });
        wait_live(&opened, cx, 2 + at);
    }
    opened.read(cx, |app| {
        let grid = app.grid_of(app.tabs[0].entity_id()).expect("a grid");
        assert_eq!(grid.len(), 4);
        for pane in grid.panes() {
            assert!(!grid.can_split(pane, Split::Right) && !grid.can_split(pane, Split::Down));
        }
    });
}

#[gpui_kit::test]
fn a_production_server_is_asked_about_first_and_again(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_log(cx, &server, true, "shop-web");
    click(&opened, cx, "container-terminal");
    assert!(dialog_open(&opened, cx));
    assert_eq!(
        label(&opened, cx, "container-confirm-command"),
        command(&server, "shop-web")
    );
    press(&opened, cx, "escape");
    wait(&opened, cx, "the question to go", |opened, cx| {
        !dialog_open(opened, cx)
    });
    assert_eq!(tabs(&opened, cx).0, 1);
    assert!(entered(&server).is_empty());

    click(&opened, cx, "container-terminal");
    click(&opened, cx, "container-confirm");
    wait(&opened, cx, "the second session", |opened, cx| {
        tabs(opened, cx).0 == 2
    });
    wait_live(&opened, cx, 1);
    wait_screen(&opened, cx, 1, ":/app#");
    type_line(&opened, cx, "exit 0");
    wait_ended(
        &opened,
        cx,
        "Оболочка в контейнере завершилась, код выхода 0.",
    );

    // Back in: the question again, with the command for the new id.
    server.state.docker.lock().unwrap().recreate("shop-web");
    click(&opened, cx, "enter-again");
    wait(&opened, cx, "the question", |opened, cx| {
        dialog_open(opened, cx)
    });
    assert_eq!(
        label(&opened, cx, "container-confirm-command"),
        command(&server, "shop-web")
    );
    assert_eq!(entered(&server).len(), 1);
    click(&opened, cx, "container-confirm");
    wait_live(&opened, cx, 1);
    wait(&opened, cx, "the second shell", |_, _| {
        entered(&server).len() == 2
    });
    assert_eq!(entered(&server)[1], command(&server, "shop-web"));
}

#[gpui_kit::test]
fn an_ended_shell_keeps_its_text_and_finds_the_container_again(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_log(cx, &server, false, "shop-web");
    let at = enter(&opened, cx);
    type_line(&opened, cx, "ls");
    wait_screen(&opened, cx, at, "package.json");

    // The container stops under the shell.
    let stop = |name: &str| {
        let mut docker = server.state.docker.lock().unwrap();
        docker.set_state(name, "exited", "Exited (0) 1 second ago");
    };
    stop("shop-web");
    wait_ended(
        &opened,
        cx,
        "Оболочка в контейнере завершилась, код выхода 137.",
    );
    assert!(screen(&opened, cx, at).contains("package.json"));

    click(&opened, cx, "enter-again");
    wait_ended(&opened, cx, "Контейнер «shop-web» не работает.");

    // Made anew with another id: found by its name, and said so.
    {
        let mut docker = server.state.docker.lock().unwrap();
        docker.recreate("shop-web");
    }
    click(&opened, cx, "enter-again");
    wait_live(&opened, cx, at);
    let short = id_of(&server, "shop-web")[..12].to_string();
    wait_screen(
        &opened,
        cx,
        at,
        &format!("Контейнер «shop-web» пересоздан, это новый: {short}"),
    );
    assert!(screen(&opened, cx, at).contains("package.json"));

    type_line(&opened, cx, "exit 127");
    wait_ended(
        &opened,
        cx,
        "Оболочка в контейнере завершилась, код выхода 127.",
    );
    server.state.docker.lock().unwrap().remove("shop-web");
    click(&opened, cx, "enter-again");
    wait_ended(&opened, cx, "Контейнера «shop-web» на сервере больше нет.");
}

#[gpui_kit::test]
fn no_shell_and_no_rights_are_told_in_words(cx: &mut TestAppContext) {
    let server = docker_server();
    server.state.docker.lock().unwrap().get("shop-web").bare = true;
    let opened = with_log(cx, &server, false, "shop-web");
    click(&opened, cx, "container-terminal");
    wait_ended(
        &opened,
        cx,
        "В контейнере «shop-web» нет оболочки (ни bash, ни sh). Так бывает у образов distroless.",
    );
    server.state.docker.lock().unwrap().mode = Mode::Denied;
    click(&opened, cx, "enter-again");
    wait_ended(
        &opened,
        cx,
        "Не удалось войти в «shop-web»: Нет прав на Docker",
    );
}

#[gpui_kit::test]
fn a_lost_connection_waits_for_the_person(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_log(cx, &server, false, "shop-web");
    let at = enter(&opened, cx);
    server.state.kill_connections();
    wait(&opened, cx, "the loss", |opened, cx| {
        see(opened, cx, at, |tab| !tab.is_live())
    });
    assert!(!see(&opened, cx, at, |tab| tab.is_retrying()));
    assert!(shown(&opened, cx, "enter-again"));
    assert_eq!(entered(&server).len(), 1);

    click(&opened, cx, "enter-again");
    type_password(&opened, cx, at);
    wait(&opened, cx, "the second shell", |_, _| {
        entered(&server).len() == 2
    });
}

#[gpui_kit::test]
fn the_split_picker_lists_the_running_containers(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_log(cx, &server, false, "shop-web");
    click(&opened, cx, "split-right");
    wait_shown(&opened, cx, "pick-container-shop-api");
    assert!(shown(&opened, cx, "pick-container-shop-db"));
    assert!(!shown(&opened, cx, "pick-container-old-report"));
    assert!(!shown(&opened, cx, "pick-container-shop-worker"));

    click(&opened, cx, "pick-container-shop-api");
    wait_live(&opened, cx, 1);
    wait_screen(&opened, cx, 1, ":/app#");
    assert_eq!(entered(&server), [command(&server, "shop-api")]);
    assert_eq!(
        label(&opened, cx, "tile-1"),
        "shop-api, контейнер на web, подключён"
    );

    // A snippet beside this terminal goes into the container.
    let inside = tab(&opened, cx, 1).downgrade();
    let app = opened.app.clone();
    let host = box_id();
    let to = opened.in_window(cx, |_, cx| {
        app.update(cx, |app, cx| {
            app.terminal_of(Some(&inside), &host, "вставлен", cx)
        })
    });
    assert_eq!(to.map(|tab| tab.downgrade()), Some(inside));
    type_line(&opened, cx, "uptime");
    wait(&opened, cx, "the line", |_, _| {
        typed(&server) == [("shop-api".to_string(), "uptime".to_string())]
    });
}

#[gpui_kit::test]
fn closing_a_container_terminal_asks(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_log(cx, &server, false, "shop-web");
    enter(&opened, cx);
    click(&opened, cx, "tab-close-1");
    assert!(dialog_open(&opened, cx));
    press(&opened, cx, "escape");
    wait(&opened, cx, "the question to go", |opened, cx| {
        !dialog_open(opened, cx)
    });
    assert_eq!(tabs(&opened, cx).0, 2);
}

#[gpui_kit::test]
fn a_narrow_log_keeps_all_its_buttons(cx: &mut TestAppContext) {
    let server = docker_server();
    let opened = with_log(cx, &server, false, "shop-web");
    opened.in_window(cx, |window, cx| {
        window.resize(size(px(720.), px(460.)));
        window.bounds_changed(cx);
        window.render_frame(cx);
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        let side = window.find("side-pane").bounds().left();
        for id in [
            "container-terminal",
            "docker-restart",
            "docker-stop",
            "container-close",
        ] {
            let bounds = window.find(id).bounds();
            assert!(bounds.right() <= side, "{id} sticks out: {bounds:?}");
        }
    });
    assert_eq!(label(&opened, cx, "container-terminal"), "Терминал");

    // With another terminal beside it, the log's tile is narrower still.
    click(&opened, cx, "split-right");
    press(&opened, cx, "enter");
    wait_live(&opened, cx, 1);
    click(&opened, cx, "tile-0");
    wait_shown(&opened, cx, "container-close");
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        let tile = window.find("tile-0").bounds().right();
        let close = window.find("container-close").bounds();
        assert!(close.right() <= tile, "{close:?} in a tile up to {tile}");
    });
}
