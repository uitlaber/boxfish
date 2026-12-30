//! UI tests of a followed file, against an SSH server inside the test process.

use crate::{
    logs::LogView,
    session::Phase,
    session_tests::{
        common::{HOME, TestServer},
        connect, log_in, see, server_host, tab, wait,
    },
    tests::{Opened, keys, open},
    tools_tests::{
        box_id, click, dialog_open, editing, editor_text, files_server, press, shown,
        type_into_editor,
    },
};
use gpui_kit::{Entity, Focusable as _, TestAppContext, test::TestWindowExt as _};

fn path() -> String {
    format!("{HOME}/app.log")
}

fn put(server: &TestServer, data: &str) {
    server
        .state
        .fs
        .lock()
        .unwrap()
        .add_file(&path(), data.as_bytes());
}

fn follow(opened: &Opened, cx: &mut TestAppContext) {
    let tab = tab(opened, cx, 0);
    opened.in_window(cx, |window, cx| {
        tab.update(cx, |tab, cx| tab.follow_log(path(), window, cx))
    });
    cx.run_until_parked();
}

fn log(opened: &Opened, cx: &mut TestAppContext) -> Entity<LogView> {
    see(opened, cx, 0, |tab| tab.side.log.clone()).unwrap()
}

fn wait_text(opened: &Opened, cx: &mut TestAppContext, text: &str) {
    wait(opened, cx, text, |opened, cx| {
        let log = log(opened, cx);
        log.read_with(cx, |log, cx| log.screen(cx).contains(text))
    });
}

fn text(opened: &Opened, cx: &mut TestAppContext) -> String {
    log(opened, cx).read_with(cx, |log, cx| log.screen(cx))
}

fn label(opened: &Opened, cx: &mut TestAppContext, id: &'static str) -> String {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.find(id).label().unwrap_or_default().to_string()
    })
}

/// A tab with the files open.
fn with_files(cx: &mut TestAppContext, server: &TestServer) -> Opened {
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", server)]);
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    click(&opened, cx, "pane-files");
    let row = format!("row:{HOME}/notes.txt");
    wait(&opened, cx, "the listing", |opened, cx| {
        shown(opened, cx, &row)
    });
    opened
}

#[gpui_kit::test]
fn a_log_is_followed_filtered_and_paused(cx: &mut TestAppContext) {
    let server = files_server();
    let mut data = String::from("INFO start\nWARNING slow\nERROR broken\n");
    put(&server, &data);
    let opened = with_files(cx, &server);
    follow(&opened, cx);
    wait_text(&opened, cx, "ERROR broken");
    assert!(!shown(&opened, cx, "terminal"));
    assert_eq!(label(&opened, cx, "log-title"), "app.log");
    assert_eq!(label(&opened, cx, "log-status"), "Слежу за файлом");
    assert_eq!(label(&opened, cx, "log-amount"), "Весь файл: 3 строки");

    // What is added appears by itself.
    data += "INFO added\n";
    put(&server, &data);
    wait_text(&opened, cx, "INFO added");

    click(&opened, cx, "log-errors");
    wait(&opened, cx, "only the errors", |opened, cx| {
        text(opened, cx).trim() == "ERROR broken"
    });
    assert_eq!(label(&opened, cx, "log-amount"), "Найдено: 1 из 4");
    click(&opened, cx, "log-errors");
    // The shortcut of the search leads to the field of the log.
    press(&opened, cx, keys("cmd-f", "ctrl-shift-f"));
    opened.in_window(cx, |window, cx| window.input("SLOW", cx));
    wait(&opened, cx, "only the word", |opened, cx| {
        text(opened, cx).trim() == "WARNING slow"
    });
    opened.in_window(cx, |window, cx| {
        for _ in 0..4 {
            window.press("backspace", cx);
        }
        window.input("нет такого", cx);
    });
    wait(&opened, cx, "nothing found", |opened, cx| {
        shown(opened, cx, "log-nothing")
    });
    opened.in_window(cx, |window, cx| {
        window.press(keys("cmd-a", "ctrl-a"), cx);
        window.press("backspace", cx);
    });
    wait_text(&opened, cx, "INFO start");

    // Stopped, it reads nothing; then it catches up.
    click(&opened, cx, "log-pause");
    assert_eq!(label(&opened, cx, "log-status"), "Остановлено");
    data += "INFO while away\n";
    put(&server, &data);
    let mut turns = 0;
    wait(&opened, cx, "three seconds", |_, _| {
        turns += 1;
        turns > 150
    });
    assert!(!text(&opened, cx).contains("while away"));
    click(&opened, cx, "log-pause");
    wait_text(&opened, cx, "while away");

    // The file is replaced, goes away and comes back.
    put(&server, "INFO another\n");
    wait_text(&opened, cx, "another");
    assert!(!text(&opened, cx).contains("while away"));
    server.state.fs.lock().unwrap().nodes.remove(&path());
    wait(&opened, cx, "the file to go", |opened, cx| {
        label(opened, cx, "log-status") == "Файла сейчас нет"
    });
    assert!(text(&opened, cx).contains("another"));
    put(&server, "INFO new\n");
    wait_text(&opened, cx, "INFO new");
}

#[gpui_kit::test]
fn older_lines_stand_still_while_new_ones_come(cx: &mut TestAppContext) {
    let server = files_server();
    let mut data: String = (0..300).map(|n| format!("INFO line {n};\n")).collect();
    put(&server, &data);
    let opened = with_files(cx, &server);
    follow(&opened, cx);
    wait_text(&opened, cx, "line 299;");
    let view = log(&opened, cx);
    let terminal = view.read_with(cx, |log, _| log.view().clone());
    terminal.update(cx, |terminal, cx| terminal.scroll_lines(100, cx));
    cx.run_until_parked();
    let before = text(&opened, cx);
    data += "INFO one\nERROR two\n";
    put(&server, &data);
    wait(&opened, cx, "the new lines", |_, cx| {
        view.read_with(cx, |log, _| log.unseen() == 2)
    });
    assert_eq!(text(&opened, cx), before);
    assert_eq!(label(&opened, cx, "log-unseen"), "Новых строк: 2");
    click(&opened, cx, "log-unseen");
    wait_text(&opened, cx, "ERROR two");
    assert!(!shown(&opened, cx, "log-unseen"));

    // Selected lines go to the clipboard and to an agent.
    terminal.update(cx, |terminal, cx| terminal.select_all(cx));
    click(&opened, cx, "log-copy");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert!(copied.unwrap().trim_end().ends_with("ERROR two"));
    assert!(!shown(&opened, cx, "log-selection"));
    terminal.update(cx, |terminal, cx| terminal.select_all(cx));
    click(&opened, cx, "log-ask");
    assert!(dialog_open(&opened, cx));
}

#[gpui_kit::test]
fn a_log_takes_the_place_of_the_editor_and_outlives_the_connection(cx: &mut TestAppContext) {
    let server = files_server();
    put(&server, "INFO start\n");
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    editing(&opened, cx);
    type_into_editor(&opened, cx, "kept ");
    // Unsaved text is asked about first.
    follow(&opened, cx);
    assert!(dialog_open(&opened, cx));
    assert!(editor_text(&opened, cx).unwrap().contains("kept "));
    press(&opened, cx, "escape");
    wait(&opened, cx, "the question to go", |opened, cx| {
        !dialog_open(opened, cx)
    });
    press(&opened, cx, keys("cmd-s", "ctrl-s"));
    wait(&opened, cx, "the save", |opened, cx| {
        let editor = see(opened, cx, 0, |tab| tab.side.editor.clone()).unwrap();
        editor.read_with(cx, |editor, _| !editor.is_dirty())
    });
    follow(&opened, cx);
    wait_text(&opened, cx, "INFO start");
    assert!(see(&opened, cx, 0, |tab| tab.side.editor.is_none()));

    // To the terminal and back.
    let terminal = see(&opened, cx, 0, |tab| tab.terminal.clone());
    click(&opened, cx, "log-terminal");
    assert!(shown(&opened, cx, "terminal"));
    opened.in_window(cx, |window, cx| {
        assert!(terminal.focus_handle(cx).is_focused(window))
    });
    assert_eq!(label(&opened, cx, "show-file"), "app.log");
    click(&opened, cx, "show-file");
    assert!(shown(&opened, cx, "log-text"));

    // The connection is lost: the lines stay, and reading goes on after.
    server.state.kill_connections();
    wait(&opened, cx, "the loss", |opened, cx| {
        see(opened, cx, 0, |tab| {
            matches!(tab.phase, Phase::Ended(Some(_)))
        })
    });
    assert_eq!(label(&opened, cx, "log-status"), "Нет связи с сервером");
    assert!(text(&opened, cx).contains("INFO start"));
    put(&server, "INFO start\nINFO after\n");
    click(&opened, cx, "reconnect");
    crate::session_tests::type_password(&opened, cx, 0);
    wait_text(&opened, cx, "INFO after");
    assert!(text(&opened, cx).contains("INFO start"));

    click(&opened, cx, "log-close");
    assert!(shown(&opened, cx, "terminal"));
    assert!(!shown(&opened, cx, "show-file"));
}

#[gpui_kit::test]
fn the_keys_work_after_the_files_give_way_to_the_snippets(cx: &mut TestAppContext) {
    let server = files_server();
    let opened = with_files(cx, &server);
    click(&opened, cx, &format!("row:{HOME}/notes.txt"));
    // The focused list goes away; the focus must not go with it.
    click(&opened, cx, "pane-snippets");
    press(&opened, cx, keys("cmd-shift-h", "ctrl-shift-h"));
    assert!(shown(&opened, cx, "nav-tunnels"));
}
