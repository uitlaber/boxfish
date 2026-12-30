//! UI tests of files, snippets and tunnels inside the window, against an SSH
//! server inside the test process.

use crate::{
    app::View,
    ask::{Agent, AskWith},
    details::DetailsTab,
    session::Phase,
    session_tests::{
        common::{HOME, ServerOptions, TestServer},
        connect, log_in, screen, see, server_host, tab, tabs, type_password, wait,
    },
    side::Pane,
    tests::{Opened, keys, open},
};
use boxfish_core::model::{Environment, Host, Snippet, Tunnel};
use boxfish_terminal::TerminalEvent;
use boxfish_tools::TunnelState;
use gpui_kit::{
    AppContext as _, Focusable as _, Modifiers, MouseButton, TestAppContext, VisualTestContext,
    point, px, size, test::TestWindowExt as _,
};
use std::{
    cell::{Cell, RefCell},
    io::{Read as _, Write as _},
    net::{TcpListener, TcpStream},
    rc::Rc,
    time::Duration,
};

/// A host id of this test alone: the core keeps live sessions by host id for
/// the whole process, and tests run side by side.
pub fn box_id() -> String {
    let test = std::thread::current();
    test.name()
        .unwrap()
        .rsplit("::")
        .next()
        .unwrap()
        .to_string()
}

pub fn click(opened: &Opened, cx: &mut TestAppContext, id: &str) {
    let id = id.to_string();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click(gpui_kit::SharedString::from(id), cx);
    });
    cx.run_until_parked();
}

pub fn press(opened: &Opened, cx: &mut TestAppContext, key: &str) {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.press(key, cx);
    });
    cx.run_until_parked();
}

pub fn shown(opened: &Opened, cx: &mut TestAppContext, id: &str) -> bool {
    let id = gpui_kit::SharedString::from(id.to_string());
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.try_find(id).is_some()
    })
}

/// The question on the screen, title and text.
pub fn dialog_open(opened: &Opened, cx: &mut TestAppContext) -> bool {
    use gpui_kit::component::WindowExt as _;
    opened.in_window(cx, |window, cx| window.has_active_dialog(cx))
}

fn close_dialog(opened: &Opened, cx: &mut TestAppContext) {
    press(opened, cx, "escape");
    wait(opened, cx, "the question to go", |opened, cx| {
        !dialog_open(opened, cx)
    });
}

pub fn lines(server: &TestServer) -> Vec<String> {
    server.state.shell_lines.lock().unwrap().clone()
}

fn wait_line(opened: &Opened, cx: &mut TestAppContext, server: &TestServer, line: &str) {
    wait(opened, cx, line, |_, _| {
        lines(server).iter().any(|l| l == line)
    });
}

pub fn files_server() -> TestServer {
    let server = TestServer::start(ServerOptions::default());
    {
        let mut fs = server.state.fs.lock().unwrap();
        fs.add_file(&format!("{HOME}/notes.txt"), b"first\n");
        fs.add_dir(&format!("{HOME}/web"));
    }
    server
}

fn file(server: &TestServer, path: &str) -> Vec<u8> {
    server.state.fs.lock().unwrap().file(path).unwrap().to_vec()
}

/// A connected tab with the file panel open and `notes.txt` in the editor.
pub fn editing(opened: &Opened, cx: &mut TestAppContext) {
    connect(opened, cx, &box_id());
    log_in(opened, cx, 0);
    click(opened, cx, "pane-files");
    let row = format!("row:{HOME}/notes.txt");
    wait(opened, cx, "the listing", |opened, cx| {
        shown(opened, cx, &row)
    });
    opened.in_window(cx, |window, cx| {
        let row = gpui_kit::SharedString::from(row.clone());
        window.double_click(row, cx);
    });
    wait(opened, cx, "the text", |opened, cx| {
        see(opened, cx, 0, |tab| tab.side.editor.is_some()) && editor_text(opened, cx).is_some()
    });
}

pub fn editor_text(opened: &Opened, cx: &mut TestAppContext) -> Option<String> {
    let editor = tab(opened, cx, 0).read_with(cx, |tab, _| tab.side.editor.clone())?;
    editor.read_with(cx, |editor, cx| editor.text(cx))
}

pub fn type_into_editor(opened: &Opened, cx: &mut TestAppContext, text: &str) {
    let editor = tab(opened, cx, 0)
        .read_with(cx, |tab, _| tab.side.editor.clone())
        .unwrap();
    opened.in_window(cx, |window, cx| {
        let handle = editor.focus_handle(cx);
        window.focus(&handle, cx);
        window.render_frame(cx);
        window.input(text, cx);
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn files_open_save_and_go_to_the_terminal(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    editing(&opened, cx);
    assert!(shown(&opened, cx, "editor"));
    assert!(!shown(&opened, cx, "terminal"));

    type_into_editor(&opened, cx, "new ");
    click(&opened, cx, "editor-save");
    wait(&opened, cx, "the save", |_, _| {
        file(&server, &format!("{HOME}/notes.txt")) != b"first\n"
    });
    assert!(
        String::from_utf8(file(&server, &format!("{HOME}/notes.txt")))
            .unwrap()
            .contains("new ")
    );

    // The header goes back to the terminal and to the file again.
    click(&opened, cx, "show-file");
    assert!(shown(&opened, cx, "terminal"));
    click(&opened, cx, "show-file");
    assert!(shown(&opened, cx, "editor"));

    // "Open in the terminal" types the command and does not run it.
    click(&opened, cx, &format!("row:{HOME}/web"));
    let files = tab(&opened, cx, 0)
        .read_with(cx, |tab, _| tab.side.files.clone())
        .unwrap();
    let directory = format!("{HOME}/web");
    opened.in_window(cx, |_, cx| {
        files.update(cx, |_, cx| {
            cx.emit(boxfish_files::FilesEvent::OpenInTerminal {
                directory: directory.clone(),
            })
        })
    });
    cx.run_until_parked();
    assert!(shown(&opened, cx, "terminal"));
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(lines(&server), Vec::<String>::new());
    press(&opened, cx, "ctrl-j");
    wait_line(&opened, cx, &server, &boxfish_files::cd_command(&directory));

    // Ctrl+W in the editor closes the file, not the tab.
    click(&opened, cx, "show-file");
    press(&opened, cx, "secondary-w");
    wait(&opened, cx, "the file to close", |opened, cx| {
        see(opened, cx, 0, |tab| tab.side.editor.is_none())
    });
    assert_eq!(tabs(&opened, cx), (1, Some(0)));
    assert!(!dialog_open(&opened, cx));
}

#[gpui_kit::test]
fn the_external_editor_is_chosen_in_the_settings(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    editing(&opened, cx);
    let exe = opened.dir.path().join("Zed.exe");
    std::fs::write(&exe, "").unwrap();
    let files = tab(&opened, cx, 0)
        .read_with(cx, |tab, _| tab.side.files.clone())
        .unwrap();

    // The menu of a file leads to the choice.
    opened.in_window(cx, |_, cx| {
        files.update(cx, |_, cx| cx.emit(boxfish_files::FilesEvent::ChooseEditor))
    });
    cx.run_until_parked();
    assert_eq!(tabs(&opened, cx), (1, None));
    assert!(shown(&opened, cx, "external-editor"));

    let app = opened.app.clone();
    let choose = |cx: &mut TestAppContext, path: &std::path::Path| {
        opened.in_window(cx, |window, cx| {
            app.update(cx, |app, cx| app.use_editor(path, window, cx));
            window.render_frame(cx);
            window
                .find("external-editor")
                .label()
                .map(|label| label.to_string())
        })
    };
    assert_eq!(choose(cx, &exe).as_deref(), Some("Zed"));
    // What is not a program changes nothing.
    let nothing = opened.dir.path().join("none.exe");
    assert_eq!(choose(cx, &nothing).as_deref(), Some("Zed"));
    assert!(opened.saved(cx, "settings.json").contains("Zed.exe"));
    // The open tab has it at once.
    let editor = tab(&opened, cx, 0).read_with(cx, |tab, _| tab.look.editor.clone());
    assert_eq!(editor.map(|editor| editor.program), Some(exe));

    // The switch here says whether old contents of files are kept.
    let keeps = |cx: &mut TestAppContext| {
        tab(&opened, cx, 0).read_with(cx, |tab, _| tab.look.versions.clone())
    };
    let dir = opened.dir.path().to_path_buf();
    assert_eq!(keeps(cx).map(|(_, on)| on), Some(true));
    click(&opened, cx, "file-versions");
    assert_eq!(keeps(cx).map(|(_, on)| on), Some(false));
    assert!(keeps(cx).is_some_and(|(data, _)| data.starts_with(&dir)));
    assert!(
        opened
            .saved(cx, "settings.json")
            .contains("\"file_versions\": false")
    );
}

/// Versions from before Boxfish could encrypt on macOS.
#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn old_versions_are_encrypted_or_deleted_from_the_settings(cx: &mut TestAppContext) {
    use boxfish_core::versions::{Versions, unencrypted};
    let opened = open(cx, Vec::new());
    let data = opened.dir.path().to_path_buf();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let versions = Versions::new(&data, "me@web-1:22", true);
    let row = |cx: &mut TestAppContext| shown(&opened, cx, "old-versions");
    let look = |cx: &mut TestAppContext| {
        click(&opened, cx, "section-look");
        click(&opened, cx, "section-files");
    };
    // An encrypted one makes the folder and is no reason for the line.
    versions.keep("/etc/a", b"new", now).unwrap();
    click(&opened, cx, "nav-settings");
    look(cx);
    assert!(!row(cx));

    let folders = std::fs::read_dir(data.join("file-versions")).unwrap();
    let folder = folders.flatten().next().unwrap().path();
    let put = |at: u64| std::fs::write(folder.join(format!("{at}-3.bin")), b"old").unwrap();
    put(now - 1000);
    put(now - 2000);
    look(cx);
    assert!(row(cx));
    click(&opened, cx, "encrypt-old-versions");
    wait(&opened, cx, "the encryption", |_, _| {
        unencrypted(&data) == 0
    });
    assert!(!row(cx));
    let texts = || -> Vec<_> {
        let list = versions.list("/etc/a");
        list.iter().map(|v| v.read().unwrap()).collect()
    };
    assert_eq!(texts(), [b"new", b"old", b"old"]);

    // Deleting asks first and leaves the encrypted ones.
    put(now - 3000);
    look(cx);
    click(&opened, cx, "delete-old-versions");
    assert!(dialog_open(&opened, cx));
    assert_eq!(unencrypted(&data), 1);
    click(&opened, cx, "ok");
    wait(&opened, cx, "the deletion", |_, _| unencrypted(&data) == 0);
    assert!(!row(cx));
    assert_eq!(texts().len(), 3);
}

#[gpui_kit::test]
fn unsaved_text_outlives_the_connection(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    editing(&opened, cx);
    type_into_editor(&opened, cx, "kept ");

    server.state.kill_connections();
    wait(&opened, cx, "the loss", |opened, cx| {
        see(opened, cx, 0, |tab| {
            matches!(tab.phase, Phase::Ended(Some(_)))
        })
    });
    let files = tab(&opened, cx, 0)
        .read_with(cx, |tab, _| tab.side.files.clone())
        .unwrap();
    assert!(files.read_with(cx, |files, _| files.is_disconnected()));
    assert!(editor_text(&opened, cx).unwrap().contains("kept "));

    // Cancelling a new attempt must not take the text away with the tab.
    click(&opened, cx, "stop-retrying");
    click(&opened, cx, "reconnect");
    click(&opened, cx, "cancel-connect");
    assert_eq!(tabs(&opened, cx), (1, Some(0)));
    assert!(editor_text(&opened, cx).unwrap().contains("kept "));

    click(&opened, cx, "reconnect");
    type_password(&opened, cx, 0);
    wait(&opened, cx, "the panel", |_, cx| {
        !files.read_with(cx, |files, _| files.is_disconnected())
    });
    assert!(editor_text(&opened, cx).unwrap().contains("kept "));
    click(&opened, cx, "editor-save");
    wait(&opened, cx, "the save", |_, _| {
        String::from_utf8(file(&server, &format!("{HOME}/notes.txt")))
            .unwrap()
            .contains("kept ")
    });
}

#[gpui_kit::test]
fn closing_names_what_would_be_lost_and_asks_once(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    editing(&opened, cx);
    type_into_editor(&opened, cx, "x");
    let lost = tab(&opened, cx, 0).read_with(cx, |tab, cx| tab.losses(cx));
    assert_eq!(lost, ["несохранённые правки в файле «notes.txt»"]);

    press(&opened, cx, keys("cmd-w", "ctrl-shift-w"));
    assert!(dialog_open(&opened, cx));
    close_dialog(&opened, cx);
    assert_eq!(tabs(&opened, cx), (1, Some(0)));

    // One question for the shell and the text together, however often asked.
    let app = opened.app.clone();
    let may = opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            app.may_close_window(window, cx) || app.may_close_window(window, cx)
        })
    });
    assert!(!may);
    assert!(dialog_open(&opened, cx));
    close_dialog(&opened, cx);

    // The shell has ended, the text is still worth a question.
    server.state.kill_connections();
    wait(&opened, cx, "the loss", |opened, cx| {
        see(opened, cx, 0, |tab| !tab.is_live())
    });
    click(&opened, cx, "tab-close-0");
    assert!(dialog_open(&opened, cx));
    click(&opened, cx, "ok");
    wait(&opened, cx, "the tab to close", |opened, cx| {
        tabs(opened, cx).0 == 0
    });
    let app = opened.app.clone();
    assert!(opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.may_close_window(window, cx))
    }));
}

#[gpui_kit::test]
fn snippets_reach_only_their_own_live_terminal(cx: &mut TestAppContext) {
    let server = files_server();
    let mut host = server_host(&box_id(), "Коробка", &server);
    host.snippets = vec![Snippet {
        id: "up".into(),
        name: "Аптайм".into(),
        command: "uptime".into(),
    }];
    let opened = open(cx, vec![host]);

    // The page and the host card show what the store holds.
    click(&opened, cx, "nav-snippets");
    assert!(shown(&opened, cx, "snippet:up"));
    click(&opened, cx, "nav-hosts");
    opened.app.update(cx, |app, cx| {
        app.details_tab = DetailsTab::Snippets;
        cx.notify();
    });
    assert!(shown(&opened, cx, "snippet:up"));

    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    click(&opened, cx, "pane-snippets");
    assert_eq!(
        see(&opened, cx, 0, |tab| tab.side.pane),
        Some(Pane::Snippets)
    );

    // A click types the command; Enter stays with the person.
    click(&opened, cx, "snippet-body:up");
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    assert_eq!(lines(&server), Vec::<String>::new());
    press(&opened, cx, "ctrl-j");
    wait_line(&opened, cx, &server, "uptime");

    // ▷ presses Enter itself (the toy shell ends lines at LF only).
    click(&opened, cx, "snippet-run:up");
    press(&opened, cx, "ctrl-j");
    wait_line(&opened, cx, &server, "uptime\r");

    // Without a live shell nothing is sent and the person is told why.
    server.state.kill_connections();
    wait(&opened, cx, "the loss", |opened, cx| {
        see(opened, cx, 0, |tab| !tab.is_live())
    });
    click(&opened, cx, "snippet-run:up");
    let problem = opened.read(cx, |app| app.problem.clone()).unwrap();
    assert_eq!(
        problem.as_ref(),
        "Сниппет не выполнен на «Коробка»: терминал отключён."
    );

    // A change reaches every open list and the disk.
    let app = opened.app.clone();
    opened.in_window(cx, |_, cx| {
        app.update(cx, |app, cx| {
            let store = app.store.as_mut().unwrap();
            store.hosts[0].snippets.clear();
            app.hosts_edited(cx);
        })
    });
    assert!(!shown(&opened, cx, "snippet:up"));
    assert!(!opened.saved(cx, "hosts.json").contains("uptime"));
}

fn echo_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for socket in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let (mut reader, mut writer) = (socket.try_clone().unwrap(), socket);
                let _ = std::io::copy(&mut reader, &mut writer);
            });
        }
    });
    port
}

fn free_port() -> u16 {
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    probe.local_addr().unwrap().port()
}

pub(crate) fn echoes(port: u16) -> bool {
    let Ok(mut socket) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut back = [0; 4];
    socket.write_all(b"ping").is_ok() && socket.read_exact(&mut back).is_ok() && &back == b"ping"
}

pub(crate) fn add_tunnel(opened: &Opened, cx: &mut TestAppContext, autostart: bool) -> u16 {
    let (port, echo) = (free_port(), echo_server());
    let app = opened.app.clone();
    opened.in_window(cx, |_, cx| {
        app.update(cx, |app, cx| {
            let store = app.store.as_mut().unwrap();
            store.tunnels = vec![Tunnel {
                id: "t".into(),
                name: "База".into(),
                host_id: box_id(),
                local_port: port,
                remote_host: "127.0.0.1".into(),
                remote_port: echo,
                autostart,
            }];
            app.sync_tools(cx);
        })
    });
    port
}

pub(crate) fn state(opened: &Opened, cx: &mut TestAppContext) -> TunnelState {
    let tunnels = opened.read(cx, |app| app.tunnels.clone()).unwrap();
    tunnels.read_with(cx, |tunnels, _| tunnels.state("t"))
}

pub(crate) fn working(opened: &Opened, cx: &mut TestAppContext) {
    wait(opened, cx, "the tunnel", |opened, cx| {
        matches!(state(opened, cx), TunnelState::Working { .. })
    });
}

#[gpui_kit::test]
fn a_tunnel_connects_through_the_usual_screen_and_outlives_the_tab(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    let port = add_tunnel(&opened, cx, false);
    click(&opened, cx, "nav-tunnels");

    // Cancelling the connection leaves the tunnel saying so.
    click(&opened, cx, "tunnel-switch:t");
    wait(&opened, cx, "the tab", |opened, cx| {
        tabs(opened, cx) == (1, Some(0))
    });
    click(&opened, cx, "cancel-connect");
    wait(&opened, cx, "the answer", |opened, cx| {
        state(opened, cx) == TunnelState::Failed("Подключение отменено".into())
    });
    assert_eq!(tabs(&opened, cx), (0, None));

    click(&opened, cx, "tunnel-switch:t");
    wait(&opened, cx, "the tab", |opened, cx| {
        tabs(opened, cx) == (1, Some(0))
    });
    log_in(&opened, cx, 0);
    working(&opened, cx);
    // The person came only to let the tunnel in: the page is back.
    wait(&opened, cx, "the page", |opened, cx| {
        tabs(opened, cx) == (1, None)
    });
    assert!(opened.read(cx, |app| app.view == View::Tunnels));
    assert!(echoes(port));
    assert_eq!(see(&opened, cx, 0, |tab| tab.side.tunnels), 1);

    // Closing the tab says the tunnel stays, and it does.
    click(&opened, cx, "tab-close-0");
    click(&opened, cx, "ok");
    wait(&opened, cx, "the tab to close", |opened, cx| {
        tabs(opened, cx).0 == 0
    });
    assert!(echoes(port));
    assert!(matches!(state(&opened, cx), TunnelState::Working { .. }));

    // Closing the window warns about it though no shell is open.
    let app = opened.app.clone();
    let may = opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.may_close_window(window, cx))
    });
    assert!(!may);
    assert_eq!(
        opened.app.read_with(cx, |app, cx| app.tunnels_on(cx)),
        ["«База»"]
    );
    close_dialog(&opened, cx);

    // Deleting the host takes the tunnel with it.
    click(&opened, cx, "nav-hosts");
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        let focus = app.read(cx).list_focus.clone();
        window.focus(&focus, cx);
        window.render_frame(cx);
    });
    press(&opened, cx, "delete");
    assert!(dialog_open(&opened, cx));
    click(&opened, cx, "ok");
    wait(&opened, cx, "the deletion", |opened, cx| {
        opened.read(cx, |app| app.store.as_ref().unwrap().hosts.is_empty())
    });
    assert!(opened.saved(cx, "tunnels.json").contains("\"tunnels\": []"));
    assert_eq!(state(&opened, cx), TunnelState::Off);
    wait(&opened, cx, "the port to close", |_, _| !echoes(port));
}

#[gpui_kit::test]
fn autostart_tunnels_follow_a_connection_and_a_wrong_password_is_told(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    let port = add_tunnel(&opened, cx, true);
    assert_eq!(state(&opened, cx), TunnelState::Off);
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    working(&opened, cx);
    // The tab was opened by the person: it stays on the screen.
    assert_eq!(tabs(&opened, cx), (1, Some(0)));
    assert!(echoes(port));
    assert!(shown(&opened, cx, "status-tunnels"));

    // A second tunnel request rides the open connection without a new tab.
    let tunnels = opened.read(cx, |app| app.tunnels.clone()).unwrap();
    opened.in_window(cx, |window, cx| {
        tunnels.update(cx, |tunnels, cx| {
            tunnels.turn_off("t", cx);
            tunnels.turn_on("t", window, cx);
        })
    });
    working(&opened, cx);
    assert_eq!(tabs(&opened, cx).0, 1);
}

#[gpui_kit::test]
fn a_save_that_fails_is_shown(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    add_tunnel(&opened, cx, false);
    // A folder in the way of the file: the write cannot succeed.
    std::fs::create_dir(opened.dir.path().join("tunnels.json")).unwrap();
    click(&opened, cx, "nav-tunnels");
    click(&opened, cx, "tunnel-x:t");
    click(&opened, cx, "tunnel-delete");
    let problem = opened.read(cx, |app| app.problem.clone());
    assert!(problem.is_some(), "the failure must be on the screen");
}

#[gpui_kit::test]
fn a_narrow_window_keeps_every_control_of_a_session(cx: &mut TestAppContext) {
    let server = files_server();
    let mut host = server_host(
        &box_id(),
        "Коробка с очень длинным названием сервера",
        &server,
    );
    host.set_environment(Environment::Production);
    let opened = open(cx, vec![host]);
    editing(&opened, cx);
    type_into_editor(&opened, cx, "x");
    opened.in_window(cx, |window, cx| {
        window.resize(size(px(720.), px(460.)));
        window.bounds_changed(cx);
        window.render_frame(cx);
    });
    cx.run_until_parked();
    for pane in ["pane-files", "pane-snippets"] {
        opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            let width = window.viewport_size().width;
            assert_eq!(width, px(720.));
            for id in [
                "show-file",
                "pane-files",
                "pane-snippets",
                "side-pane",
                "editor",
            ] {
                let bounds = window.find(id).bounds();
                assert!(bounds.right() <= width, "{id} sticks out: {bounds:?}");
                assert!(bounds.size.width > px(20.), "{id} is squeezed: {bounds:?}");
            }
            assert!(window.find("editor").bounds().size.width >= px(350.));
        });
        if pane == "pane-files" {
            click(&opened, cx, "pane-snippets");
        }
    }
}

#[gpui_kit::test]
fn the_pane_is_dragged_within_its_limits_and_remembered(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    click(&opened, cx, "pane-snippets");
    let width = |opened: &Opened, cx: &mut TestAppContext| {
        opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window.find("side-pane").bounds().size.width
        })
    };
    assert_eq!(width(&opened, cx), px(310.));
    for (to, expected) in [(780., 400.), (100., 600.), (1175., 240.), (730., 450.)] {
        let mut visual = VisualTestContext::from_window(opened.window.into(), cx);
        let edge = opened.in_window(&mut visual.cx, |window, cx| {
            window.render_frame(cx);
            window.find("pane-edge").bounds().center()
        });
        let to = point(px(to), edge.y);
        visual.simulate_mouse_down(edge, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            edge + point(px(-4.), px(0.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(width(&opened, cx), px(expected));
    }
    assert!(
        opened
            .saved(cx, "settings.json")
            .contains("\"side_width\": 450")
    );
}

#[gpui_kit::test]
fn the_host_settings_can_be_dragged_wider(cx: &mut TestAppContext) {
    let opened = open(cx, vec![Host::new("Коробка", "box.example.com")]);
    let width = |opened: &Opened, cx: &mut TestAppContext| {
        opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window.find("host-details").bounds().size.width
        })
    };
    assert_eq!(width(&opened, cx), px(300.));
    for (to, expected) in [(780., 400.), (100., 600.), (1175., 260.), (730., 450.)] {
        let mut visual = VisualTestContext::from_window(opened.window.into(), cx);
        let edge = opened.in_window(&mut visual.cx, |window, cx| {
            window.render_frame(cx);
            window.find("details-edge").bounds().center()
        });
        let to = point(px(to), edge.y);
        visual.simulate_mouse_down(edge, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(
            edge + point(px(-4.), px(0.)),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(width(&opened, cx), px(expected));
    }
    assert!(
        opened
            .saved(cx, "settings.json")
            .contains("\"details_width\": 450")
    );
    // A small window keeps room for the list and does not forget the width.
    cx.simulate_window_resize(opened.window.into(), size(px(720.), px(460.)));
    cx.run_until_parked();
    assert_eq!(width(&opened, cx), px(260.));
    cx.simulate_window_resize(opened.window.into(), size(px(1180.), px(740.)));
    cx.run_until_parked();
    assert_eq!(width(&opened, cx), px(450.));
}

#[gpui_kit::test]
fn text_from_the_old_address_never_reaches_the_new_one(cx: &mut TestAppContext) {
    let (old, new) = (files_server(), files_server());
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &old)]);
    editing(&opened, cx);
    type_into_editor(&opened, cx, "secret ");

    old.state.kill_connections();
    wait(&opened, cx, "the loss", |opened, cx| {
        see(opened, cx, 0, |tab| !tab.is_live())
    });
    let app = opened.app.clone();
    opened.in_window(cx, |_, cx| {
        app.update(cx, |app, cx| {
            app.store.as_mut().unwrap().hosts[0].port = new.port;
            app.hosts_edited(cx);
        })
    });
    click(&opened, cx, "reconnect");
    log_in(&opened, cx, 0);
    assert!(shown(&opened, cx, "stale-mark"));
    assert!(editor_text(&opened, cx).unwrap().contains("secret "));
    click(&opened, cx, "editor-save");
    std::thread::sleep(Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(file(&new, &format!("{HOME}/notes.txt")), b"first\n");
    assert!(editor_text(&opened, cx).unwrap().contains("secret "));
}

/// Opens the picker and types into it.
fn look_for(opened: &Opened, cx: &mut TestAppContext, query: &str) {
    press(opened, cx, keys("cmd-k", "ctrl-shift-k"));
    opened.in_window(cx, |window, cx| window.input(query, cx));
    cx.run_until_parked();
}

#[gpui_kit::test]
fn the_picker_finds_snippets_tunnels_and_actions(cx: &mut TestAppContext) {
    let server = files_server();
    let mut own = server_host(&box_id(), "Коробка", &server);
    own.snippets = vec![
        Snippet {
            id: "logs".into(),
            name: "Хвост журнала".into(),
            command: "tail journal\n".into(),
        },
        Snippet {
            id: "pick".into(),
            name: "Выбор".into(),
            command: "cat {{что}}".into(),
        },
    ];
    let opened = open(cx, vec![own]);
    let port = add_tunnel(&opened, cx, false);

    // Only hosts until something is typed, and no snippets without a shell.
    press(&opened, cx, keys("cmd-k", "ctrl-shift-k"));
    assert!(shown(&opened, cx, &format!("pick-{}", box_id())));
    assert!(!shown(&opened, cx, "pick-tunnel-t"));
    press(&opened, cx, "escape");
    look_for(&opened, cx, "журнал");
    assert!(!shown(&opened, cx, "pick-snippet-logs"));
    press(&opened, cx, "escape");

    let at = connect(&opened, cx, &box_id());
    log_in(&opened, cx, at);

    // A snippet lands on the prompt and is not run.
    look_for(&opened, cx, "ЖУРНАЛ хвост");
    assert!(shown(&opened, cx, "pick-snippet-logs"));
    assert!(!shown(&opened, cx, &format!("pick-{}", box_id())));
    press(&opened, cx, "enter");
    assert!(opened.read(cx, |app| app.switcher.is_none()));
    // The toy shell takes a line at LF, so an Enter of ours would stay in it as
    // a CR and the line would differ.
    press(&opened, cx, "ctrl-j");
    wait(&opened, cx, "the command", |_, _| {
        let lines = server.state.shell_lines.lock().unwrap();
        lines.iter().any(|line| line.contains("tail journal"))
    });
    assert!(
        server
            .state
            .shell_lines
            .lock()
            .unwrap()
            .iter()
            .any(|line| line == "tail journal"),
        "{:?}",
        server.state.shell_lines.lock().unwrap()
    );

    // One with variables opens its fields in the panel and sends nothing.
    look_for(&opened, cx, "выбор");
    press(&opened, cx, "enter");
    assert_eq!(
        see(&opened, cx, 0, |tab| tab.side.pane),
        Some(Pane::Snippets)
    );
    assert!(shown(&opened, cx, "snippet-fill"));
    opened.in_window(cx, |window, cx| window.input("shop", cx));
    cx.run_until_parked();
    press(&opened, cx, "enter");
    assert!(!shown(&opened, cx, "snippet-fill"));
    // The keys are back at the terminal, where Enter is the person's.
    press(&opened, cx, "ctrl-j");
    wait_line(&opened, cx, &server, "cat shop");

    // Esc sends nothing and gives the keys back to the terminal.
    click(&opened, cx, "snippet-body:pick");
    press(&opened, cx, "escape");
    assert!(!shown(&opened, cx, "snippet-fill"));
    opened.in_window(cx, |window, cx| window.input("echo back", cx));
    press(&opened, cx, "ctrl-j");
    wait_line(&opened, cx, &server, "echo back");

    // A tunnel is switched on and off in place.
    look_for(&opened, cx, "база");
    press(&opened, cx, "enter");
    working(&opened, cx);
    assert!(echoes(port));
    look_for(&opened, cx, "база");
    click(&opened, cx, "pick-tunnel-t");
    wait(&opened, cx, "the tunnel to stop", |opened, cx| {
        state(opened, cx) == TunnelState::Off
    });
    assert_eq!(tabs(&opened, cx), (1, Some(0)));

    // A command acts on the terminal the picker was opened over.
    look_for(&opened, cx, "терминал справа");
    press(&opened, cx, "enter");
    assert!(opened.read(cx, |app| {
        app.switcher.as_ref().is_some_and(|it| it.split.is_some())
    }));
    // Beside a terminal only a host can go.
    opened.in_window(cx, |window, cx| window.input("база", cx));
    cx.run_until_parked();
    assert!(!shown(&opened, cx, "pick-tunnel-t"));
    press(&opened, cx, "escape");

    // Pages and the sections of the settings.
    look_for(&opened, cx, "настройки");
    assert!(shown(&opened, cx, "pick-page-Настройки"));
    press(&opened, cx, "escape");
    look_for(&opened, cx, "настройки терминал");
    press(&opened, cx, "enter");
    assert!(opened.read(cx, |app| app.view == View::Settings));
    assert!(opened.read(cx, |app| app.section == crate::settings::Section::Terminal));
    assert_eq!(tabs(&opened, cx), (1, None));
}

#[gpui_kit::test]
fn a_selection_is_copied_or_asked_about(cx: &mut TestAppContext) {
    let asked: Rc<RefCell<Vec<(String, String)>>> = Rc::default();
    let refuse = Rc::new(Cell::new(true));
    let server = files_server();
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    let (log, no) = (asked.clone(), refuse.clone());
    cx.update(|cx| {
        cx.set_global(AskWith {
            agents: ["Claude Code", "Codex"]
                .map(|name| Agent {
                    name,
                    program: "agent.exe".into(),
                })
                .into(),
            launch: Rc::new(move |agent, question| {
                if no.get() {
                    return Err("Не удалось открыть".into());
                }
                log.borrow_mut().push((agent.name.into(), question.into()));
                Ok(())
            }),
        })
    });
    let at = connect(&opened, cx, &box_id());
    log_in(&opened, cx, at);
    opened.in_window(cx, |window, cx| window.input("bad @/etc/passwd", cx));
    press(&opened, cx, "ctrl-j");
    wait(&opened, cx, "the echo", |opened, cx| {
        screen(opened, cx, 0).contains("/etc/passwd")
    });
    assert!(!shown(&opened, cx, "selection-bar"));

    // Copying takes the selection and the bar away.
    press(&opened, cx, keys("cmd-a", "ctrl-shift-a"));
    assert!(shown(&opened, cx, "selection-bar"));
    click(&opened, cx, "selection-copy");
    assert!(!shown(&opened, cx, "selection-bar"));
    let clipboard = |cx: &mut TestAppContext| {
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap()
    };
    assert!(clipboard(cx).contains("bad @/etc/passwd"));

    // Beside a word the bar is right under its line.
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        let word = gpui_kit::test::ClickOptions::new()
            .with_offset(point(px(24.), px(20.)))
            .with_count(2);
        window.click_with_options("terminal", word, cx);
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        let top = window.find("terminal").bounds().top();
        let under = window.find("selection-bar").bounds().top() - top;
        assert!(under > px(24.) && under < px(60.), "{under:?}");
    });

    // The bar stands on the terminal and a click on it does not select anew.
    press(&opened, cx, keys("cmd-a", "ctrl-shift-a"));
    click(&opened, cx, "selection-ask");
    assert!(shown(&opened, cx, "ask-text"));
    click(&opened, cx, "ask-copy");
    let text = clipboard(cx);
    assert!(text.contains("Что это значит") && text.contains("bad @/etc/passwd"));
    // Nothing tells the agent where the text is from.
    assert!(!text.contains("127.0.0.1") && !text.contains("Коробка"));

    // A failure is told in the dialog, which stays.
    click(&opened, cx, "ask-open");
    assert!(shown(&opened, cx, "ask-error"));
    refuse.set(false);
    click(&opened, cx, "ask-open");
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(!shown(&opened, cx, "ask-text"));
    let (agent, question) = asked.borrow()[0].clone();
    assert_eq!(agent, "Claude Code");
    assert!(question.contains("bad @") && !question.contains("@/etc"));
    assert_eq!(asked.borrow().len(), 1);

    // Typing goes to the terminal again and drops the selection.
    opened.in_window(cx, |window, cx| window.input("x", cx));
    cx.run_until_parked();
    assert!(!shown(&opened, cx, "selection-bar"));
}

#[gpui_kit::test]
fn commands_show_their_result_when_the_host_asks_for_it(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    click(&opened, cx, &format!("host-{}", box_id()));
    // The switch is the last in the form.
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        let down = gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-2000.)));
        window.scroll("host-user", down, cx);
    });
    click(&opened, cx, "host-blocks");
    assert!(opened.saved(cx, "hosts.json").contains("\"blocks\": true"));
    let at = connect(&opened, cx, &box_id());
    log_in(&opened, cx, at);
    let marked = &server.state.marked_shells;
    assert_eq!(marked.load(std::sync::atomic::Ordering::SeqCst), 1);

    let terminal = tab(&opened, cx, 0).read_with(cx, |tab, _| tab.terminal.clone());
    let say = |opened: &Opened, cx: &mut TestAppContext, text: &str, seen: &str| {
        terminal.read_with(cx, |terminal, _| terminal.write(text.as_bytes()));
        wait(opened, cx, seen, |opened, cx| {
            screen(opened, cx, 0).contains(seen)
        });
    };
    const PROMPT: &str = "\x1b]133;A\x07$ \x1b]133;B\x07";
    let ran = |command: &str, output: &str, code: i32| {
        format!("{command}\r\n\x1b]133;C\x07{output}\r\n\x1b]133;D;{code}\x07{PROMPT}")
    };
    let text = format!(
        "{PROMPT}{}{}",
        ran("pull", "up to date", 0),
        ran("build it", "no vite", 2)
    );
    say(&opened, cx, &text, "no vite");
    wait(&opened, cx, "the blocks", |opened, cx| {
        shown(opened, cx, "block-2")
    });
    let label = |opened: &Opened, cx: &mut TestAppContext, id: &'static str| {
        opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window.find(id).label().unwrap().to_string()
        })
    };
    assert_eq!(label(&opened, cx, "block-result-1"), "0,0 с");
    assert!(label(&opened, cx, "block-result-2").starts_with("ошибка 2 · 0,"));
    assert!(!shown(&opened, cx, "block-copy-1"));

    click(&opened, cx, "block-copy-2");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("build it\nno vite"));

    // Repeating puts the command on the prompt and does not run it.
    click(&opened, cx, "block-again-2");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(lines(&server), Vec::<String>::new());
    press(&opened, cx, "ctrl-j");
    wait_line(&opened, cx, &server, "build it");

    // While something runs there is no prompt to repeat it on.
    say(&opened, cx, "sleep\r\n\x1b]133;C\x07busy", "busy");
    assert!(shown(&opened, cx, "block-copy-2"));
    assert!(!shown(&opened, cx, "block-again-2"));
}

#[gpui_kit::test]
fn the_end_of_a_long_command_is_told_when_nobody_looks(cx: &mut TestAppContext) {
    let server = files_server();
    let mut host = server_host(&box_id(), "Коробка", &server);
    host.blocks = true;
    let opened = open(cx, vec![host]);
    cx.update(|cx| cx.set_app_identity("test", "test"));
    let at = connect(&opened, cx, &box_id());
    log_in(&opened, cx, at);
    let terminal = tab(&opened, cx, 0).read_with(cx, |tab, _| tab.terminal.clone());
    terminal.read_with(cx, |terminal, _| {
        let run = "npm run s3cret\r\n\x1b]133;C\x07built\r\n\x1b]133;D;1\x07";
        terminal.write(format!("\x1b]133;A\x07$ \x1b]133;B\x07{run}").as_bytes())
    });
    wait(&opened, cx, "the block", |opened, cx| {
        shown(opened, cx, "block-1")
    });
    let done = |opened: &Opened, cx: &mut TestAppContext, code: i32, secs: u64| {
        let took = Duration::from_secs(secs);
        let code = Some(code);
        terminal.update(cx, |_, cx| {
            cx.emit(TerminalEvent::CommandDone { id: 1, code, took })
        });
        cx.run_until_parked();
        opened.in_window(cx, |window, cx| window.render_frame(cx));
    };
    let look_away = |opened: &Opened, cx: &mut TestAppContext| {
        VisualTestContext::from_window(opened.window.into(), cx).deactivate_window();
        cx.run_until_parked();
    };

    // In front of the person, and for a short command, nothing comes.
    opened.in_window(cx, |window, _| window.activate_window());
    cx.run_until_parked();
    done(&opened, cx, 1, 252);
    look_away(&opened, cx);
    done(&opened, cx, 1, 29);
    assert!(cx.delivered_system_notifications().is_empty());

    done(&opened, cx, 1, 252);
    let out = cx.delivered_system_notifications();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].title, "Коробка: ошибка 1");
    assert_eq!(out[0].body, "npm · 4 мин 12 с");

    // A click brings the window up with the tab of the command.
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.show_tab(None, window, cx))
    });
    cx.simulate_system_notification_response(gpui_kit::SystemNotificationResponse {
        tag: out[0].tag.clone(),
        action_id: None,
    });
    cx.run_until_parked();
    assert_eq!(opened.read(cx, |app| app.current), Some(0));
    assert!(opened.in_window(cx, |window, _| window.is_window_active()));

    // Switched off in the settings.
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            app.change_settings(|s| s.command_notifications = false, window, cx)
        })
    });
    look_away(&opened, cx);
    let before = cx.shown_system_notifications().len();
    done(&opened, cx, 0, 252);
    assert_eq!(cx.shown_system_notifications().len(), before);
}

#[gpui_kit::test]
fn passwords_are_hidden_from_an_agent_until_asked(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    let at = connect(&opened, cx, &box_id());
    log_in(&opened, cx, at);
    let terminal = tab(&opened, cx, 0).read_with(cx, |tab, _| tab.terminal.clone());
    terminal.read_with(cx, |terminal, _| {
        terminal.write(b"DB_PASSWORD=s3cret\r\nfailed\r\n")
    });
    wait(&opened, cx, "the output", |opened, cx| {
        screen(opened, cx, 0).contains("failed")
    });
    press(&opened, cx, keys("cmd-a", "ctrl-shift-a"));
    click(&opened, cx, "selection-ask");
    let copied = |opened: &Opened, cx: &mut TestAppContext| {
        click(opened, cx, "ask-copy");
        let item = cx.read_from_clipboard().unwrap();
        item.text().unwrap()
    };
    let text = copied(&opened, cx);
    assert!(text.contains("DB_PASSWORD=скрыто") && !text.contains("s3cret"));
    click(&opened, cx, "ask-show-raw");
    assert!(copied(&opened, cx).contains("DB_PASSWORD=s3cret"));
    click(&opened, cx, "ask-show-raw");
    assert!(!copied(&opened, cx).contains("s3cret"));
}

#[gpui_kit::test]
fn the_order_of_files_is_remembered_and_the_same_in_every_tab(cx: &mut TestAppContext) {
    let server = files_server();
    server
        .state
        .fs
        .lock()
        .unwrap()
        .add_file(&format!("{HOME}/big.txt"), &[b'a'; 99]);
    server
        .state
        .fs
        .lock()
        .unwrap()
        .add_file(&format!("{HOME}/zoo.txt"), &[b'a'; 50]);
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    let names = |cx: &mut TestAppContext, at: usize| {
        let files = tab(&opened, cx, at).read_with(cx, |tab, _| tab.side.files.clone());
        files.map(|files| files.read_with(cx, |files, _| files.visible_names()))
    };
    let show = |cx: &mut TestAppContext, at: usize| {
        click(&opened, cx, "pane-files");
        wait(&opened, cx, "the listing", |_, cx| {
            names(cx, at).is_some_and(|names| names.len() == 4)
        });
    };
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    show(cx, 0);
    assert_eq!(
        names(cx, 0).unwrap(),
        ["web", "big.txt", "notes.txt", "zoo.txt"]
    );
    click(&opened, cx, "files-sort-size");
    assert_eq!(
        names(cx, 0).unwrap(),
        ["web", "big.txt", "zoo.txt", "notes.txt"]
    );
    assert!(
        opened
            .saved(cx, "settings.json")
            .contains("\"by\": \"size\"")
    );

    // A new tab begins with it, and a change there reaches the first one.
    let at = connect(&opened, cx, &box_id());
    crate::session_tests::wait_live(&opened, cx, at);
    show(cx, at);
    assert_eq!(names(cx, at).unwrap(), names(cx, 0).unwrap());
    click(&opened, cx, "files-sort-size");
    assert_eq!(
        names(cx, 0).unwrap(),
        ["web", "notes.txt", "zoo.txt", "big.txt"]
    );
}

#[gpui_kit::test]
fn paired_files_keep_selection_and_copy_in_both_directions(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    click(&opened, cx, "pane-files");
    let remote_row = format!("row:{HOME}/notes.txt");
    wait(&opened, cx, "files", |o, cx| shown(o, cx, &remote_row));
    let tab = tab(&opened, cx, 0);
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    std::fs::write(dir.join("page.html"), b"page").unwrap();
    // Supply an isolated home before opening the computer for the first time.
    let local = tab.update(cx, |tab, cx| {
        assert!(tab.side.computer.is_none());
        let local = tab
            .side
            .files
            .clone()
            .unwrap()
            .update(cx, |files, cx| cx.new(|cx| files.computer(dir, cx)));
        tab.side.computer = Some(local.clone());
        local
    });
    click(&opened, cx, "files-computer");
    let root = local.read_with(cx, |p, _| p.root().to_owned());
    let row = format!("row:{root}/page.html");
    wait(&opened, cx, "local home", |o, cx| shown(o, cx, &row));
    click(&opened, cx, &row);
    for key in ["enter", "f2", "escape"] {
        press(&opened, cx, key);
    }
    assert!(!dialog_open(&opened, cx));
    press(&opened, cx, "f6");
    wait(&opened, cx, "upload", |_, _| {
        server
            .state
            .fs
            .lock()
            .unwrap()
            .file(&format!("{HOME}/page.html"))
            == Some(b"page".as_slice())
    });
    click(&opened, cx, &remote_row);
    press(&opened, cx, "f6");
    click(&opened, cx, "files-terminal");
    assert!(shown(&opened, cx, "terminal"));
    assert!(!shown(&opened, cx, &row));
    wait(&opened, cx, "download", |_, _| {
        std::fs::read(dir.join("notes.txt")).is_ok_and(|data| data == b"first\n")
    });
    click(&opened, cx, "files-computer");
    assert!(shown(&opened, cx, &row));
    assert_eq!(
        local.read_with(cx, |p, _| p.selected_paths()),
        [format!("{root}/page.html")]
    );
    assert_eq!(
        tab.read_with(cx, |tab, cx| tab
            .side
            .files
            .as_ref()
            .unwrap()
            .read(cx)
            .selected_paths()),
        [format!("{HOME}/notes.txt")]
    );
    click(&opened, cx, "pane-files");
    assert!(shown(&opened, cx, "terminal"));
    assert!(!shown(&opened, cx, "side-pane"));
}

#[gpui_kit::test]
fn dragging_between_panels_targets_folders_and_empty_space(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    click(&opened, cx, "pane-files");
    let notes = format!("row:{HOME}/notes.txt");
    let web = format!("row:{HOME}/web");
    wait(&opened, cx, "server files", |o, cx| shown(o, cx, &notes));
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    std::fs::create_dir(dir.join("saved")).unwrap();
    std::fs::write(dir.join("page.html"), b"page").unwrap();
    let root = tab(&opened, cx, 0).update(cx, |tab, cx| {
        let local = tab
            .side
            .files
            .clone()
            .unwrap()
            .update(cx, |files, cx| cx.new(|cx| files.computer(dir, cx)));
        let root = local.read(cx).root().to_owned();
        tab.side.computer = Some(local);
        root
    });
    click(&opened, cx, "files-computer");
    let page = format!("row:{root}/page.html");
    let saved = format!("row:{root}/saved");
    wait(&opened, cx, "local files", |o, cx| shown(o, cx, &page));
    let drag = |cx: &mut TestAppContext, from: &str, folder: &str, empty: bool| {
        let (start, end) = opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            let start = window
                .find(gpui_kit::SharedString::from(from.to_owned()))
                .bounds()
                .center();
            let mut end = window
                .find(gpui_kit::SharedString::from(folder.to_owned()))
                .bounds()
                .center();
            if empty {
                end.y += px(160.);
            }
            (start, end)
        });
        let mut visual = VisualTestContext::from_window(opened.window.into(), cx);
        let left = MouseButton::Left;
        let modifiers = Modifiers::default();
        visual.simulate_mouse_down(start, left, modifiers);
        visual.simulate_mouse_move(start + point(px(12.), px(0.)), left, modifiers);
        visual.simulate_mouse_move(end, left, modifiers);
        visual.simulate_mouse_up(end, left, modifiers);
        cx.run_until_parked();
    };
    for empty in [false, true] {
        drag(cx, &page, &web, empty);
        let uploaded = if empty {
            format!("{HOME}/page.html")
        } else {
            format!("{HOME}/web/page.html")
        };
        wait(&opened, cx, "dropped on server", |_, _| {
            server.state.fs.lock().unwrap().file(&uploaded) == Some(b"page".as_slice())
        });
        drag(cx, &notes, &saved, empty);
        let downloaded = dir.join(if empty {
            "notes.txt"
        } else {
            "saved/notes.txt"
        });
        wait(&opened, cx, "dropped on computer", |_, _| {
            std::fs::read(&downloaded).is_ok_and(|bytes| bytes == b"first\n")
        });
        if !empty {
            assert!(!dir.join("notes.txt").exists());
            assert!(
                !server
                    .state
                    .fs
                    .lock()
                    .unwrap()
                    .exists(&format!("{HOME}/page.html"))
            );
        }
    }
}

#[gpui_kit::test]
fn favorite_folders_are_kept_per_server_and_for_this_computer(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = open(
        cx,
        vec![
            server_host(&box_id(), "Коробка", &server),
            server_host("other", "Другой", &server),
        ],
    );
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    click(&opened, cx, "pane-files");
    let notes = format!("row:{HOME}/notes.txt");
    wait(&opened, cx, "files", |o, cx| shown(o, cx, &notes));
    let first = tab(&opened, cx, 0);
    let second_at = connect(&opened, cx, &box_id());
    crate::session_tests::wait_live(&opened, cx, second_at);
    opened.in_window(cx, |window, cx| {
        opened
            .app
            .update(cx, |app, cx| app.show_tab(Some(0), window, cx))
    });

    click(&opened, cx, "files-favorite-star");
    let kept = |cx: &mut TestAppContext, id: &str| {
        opened.read(cx, |app| {
            let store = app.store.as_ref().unwrap();
            store.host(id).unwrap().favorite_folders.clone()
        })
    };
    let id = box_id();
    assert_eq!(kept(cx, &id), [HOME]);
    assert!(kept(cx, "other").is_empty());
    // Written at once, and read back by the next start.
    let (store, _) = boxfish_core::store::Store::open(opened.dir.path()).unwrap();
    assert_eq!(store.host(&id).unwrap().favorite_folders, [HOME]);
    assert!(store.host("other").unwrap().favorite_folders.is_empty());

    // The other tab of the server knows at once; nothing is stale.
    let other = tab(&opened, cx, second_at);
    for tab in [&first, &other] {
        tab.read_with(cx, |tab, _| {
            assert_eq!(tab.host.favorite_folders, [HOME]);
            assert!(!tab.side.stale);
            assert!(!tab.moved());
        });
    }

    // A press in the terminal closes the list, and the keyboard goes to it.
    click(&opened, cx, "files-favorites");
    click(&opened, cx, "terminal");
    assert!(!shown(&opened, cx, "files-favorites-list"));
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        assert!(
            first
                .read(cx)
                .terminal
                .focus_handle(cx)
                .contains_focused(window, cx)
        );
    });

    // Editing the host in the form leaves the list alone.
    opened.app.update(cx, |app, cx| {
        let store = app.store.as_mut().unwrap();
        assert_eq!(store.host(&id).unwrap().favorite_folders, [HOME]);
        app.selected = Some(id.clone());
        cx.notify();
    });
    opened.in_window(cx, |window, cx| {
        opened
            .app
            .update(cx, |app, cx| app.show_host_settings(id.clone(), window, cx))
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| window.render_frame(cx));
    opened.replace_text(cx, "host-name", "Новое имя");
    let saved = opened.saved(cx, "hosts.json");
    assert!(saved.contains("Новое имя"));
    assert_eq!(kept(cx, &id), [HOME]);

    // The computer's list is in the settings.
    opened.in_window(cx, |window, cx| {
        opened
            .app
            .update(cx, |app, cx| app.show_tab(Some(0), window, cx))
    });
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let local = first.update(cx, |tab, cx| {
        let files = tab.side.files.clone().unwrap();
        let local = files.update(cx, |files, cx| cx.new(|cx| files.computer(dir, cx)));
        tab.side.computer = Some(local.clone());
        local
    });
    click(&opened, cx, "files-computer");
    let root = local.read_with(cx, |p, _| p.root().to_owned());
    opened.in_window(cx, |_, cx| {
        local.update(cx, |_, cx| {
            cx.emit(boxfish_files::FilesEvent::Favorite {
                path: root.clone(),
                on: true,
            })
        });
    });
    cx.run_until_parked();
    let (store, _) = boxfish_core::store::Store::open(opened.dir.path()).unwrap();
    assert_eq!(store.settings.local_favorite_folders, [root]);
    assert_eq!(store.host(&id).unwrap().favorite_folders, [HOME]);

    // A host taken off the list while its tab is open has nowhere to keep them.
    opened.in_window(cx, |window, cx| {
        opened
            .app
            .update(cx, |app, cx| app.delete_host(&id, window, cx))
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        opened
            .app
            .update(cx, |app, cx| app.show_tab(Some(0), window, cx))
    });
    click(&opened, cx, "files-terminal");
    click(&opened, cx, "files-favorite-star");
    click(&opened, cx, "files-favorites");
    assert!(shown(&opened, cx, "files-favorites-note"));
    opened.read(cx, |app| {
        let store = app.store.as_ref().unwrap();
        assert!(store.host(&id).is_none());
        assert_eq!(store.settings.local_favorite_folders.len(), 1);
    });
}
