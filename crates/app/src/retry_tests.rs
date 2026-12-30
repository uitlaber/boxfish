//! UI tests of a connection that is lost and comes back by itself.

use crate::{
    session::{Ask, Phase},
    session_tests::{
        common::{ServerOptions, TestServer, new_key},
        connect, log_in, screen, see, server_host, tab, tabs, wait, wait_for_password_question,
        wait_live,
    },
    tests::{Opened, open},
    tools_tests::{box_id, click, shown},
};
use boxfish_core::model::AuthMethod;
use gpui_kit::{TestAppContext, test::TestWindowExt as _};
use russh::keys::{Algorithm, ssh_key::LineEnding};
use std::sync::atomic::Ordering;

/// A host that lets in by a key, so nothing has to be typed.
fn by_key(cx: &mut TestAppContext) -> (TestServer, Opened) {
    let key = new_key(Algorithm::Ed25519);
    let server = TestServer::start(ServerOptions {
        authorized: vec![key.public_key().clone()],
        ..ServerOptions::default()
    });
    let mut host = server_host(&box_id(), "Коробка", &server);
    host.auth = AuthMethod::Key;
    host.blocks = true;
    let opened = open(cx, vec![host]);
    let dir = opened.dir.path().join("ssh");
    std::fs::create_dir_all(&dir).unwrap();
    key.write_openssh_file(dir.join("id_ed25519"), LineEnding::LF)
        .unwrap();
    connect(&opened, cx, &box_id());
    wait(&opened, cx, "the key question", |opened, cx| {
        see(opened, cx, 0, |tab| {
            matches!(tab.ask, Some(Ask::HostKey(_)))
        })
    });
    click(&opened, cx, "trust-key");
    wait_live(&opened, cx, 0);
    wait(&opened, cx, "the greeting", |opened, cx| {
        screen(opened, cx, 0).contains("ready")
    });
    (server, opened)
}

fn wait_retrying(opened: &Opened, cx: &mut TestAppContext) {
    wait(opened, cx, "the loss", |opened, cx| {
        see(opened, cx, 0, |tab| tab.is_retrying())
    });
}

fn bar(opened: &Opened, cx: &mut TestAppContext) -> String {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.find("retrying").label().unwrap().to_string()
    })
}

#[gpui_kit::test]
fn a_lost_connection_comes_back_by_itself(cx: &mut TestAppContext) {
    let (server, opened) = by_key(cx);
    let terminal = see(&opened, cx, 0, |tab| tab.terminal.clone());
    // A long command runs in a folder, on the screen of an editor.
    let work = "\x1b]133;W;/srv/shop\x07\x1b]133;A\x07$ \x1b]133;B\x07vim\r\n\x1b]133;C\x07";
    terminal.read_with(cx, |terminal, _| {
        terminal.write(format!("{work}\x1b[?1049h\x1b[?1000h\x1b[?2004h~").as_bytes())
    });
    wait(&opened, cx, "the editor", |opened, cx| {
        !screen(opened, cx, 0).contains("ready")
    });

    server.state.away.store(true, Ordering::SeqCst);
    server.state.kill_connections();
    wait_retrying(&opened, cx);
    assert!(bar(&opened, cx).starts_with("Связь потеряна. Подключусь через "));
    assert!(!shown(&opened, cx, "ended"));
    let before = server.state.accepted.load(Ordering::SeqCst);
    // The server is away: the attempts go on, and the screen stays.
    wait(&opened, cx, "two more attempts", |opened, cx| {
        assert!(!shown(opened, cx, "connect-screen"));
        server.state.accepted.load(Ordering::SeqCst) >= before + 2
    });
    server.state.away.store(false, Ordering::SeqCst);
    wait_live(&opened, cx, 0);
    assert!(!shown(&opened, cx, "retrying"));
    wait(&opened, cx, "the new shell", |opened, cx| {
        let text = screen(opened, cx, 0);
        text.contains("── Подключился снова в ") && text.matches("ready").count() == 2
    });
    let mode = terminal.read_with(cx, |terminal, _| terminal.mode());
    use boxfish_terminal::TermMode;
    assert!(!mode.intersects(
        TermMode::ALT_SCREEN | TermMode::MOUSE_REPORT_CLICK | TermMode::BRACKETED_PASTE
    ));
    // The shell starts where the old one was, and repeats nothing.
    let command = server.state.marked_command.lock().unwrap().clone();
    assert!(command.contains("/srv/shop"), "{command}");
    assert!(server.state.shell_lines.lock().unwrap().is_empty());
    assert_eq!(tabs(&opened, cx), (1, Some(0)));

    // The person's own exit is not a loss.
    crate::session_tests::type_line(&opened, cx, "exit 0");
    wait(&opened, cx, "the end", |opened, cx| {
        see(opened, cx, 0, |tab| matches!(tab.phase, Phase::Ended(None)))
    });
    assert!(shown(&opened, cx, "ended"));
    assert!(!see(&opened, cx, 0, |tab| tab.is_retrying()));
}

#[gpui_kit::test]
fn attempts_stop_when_told(cx: &mut TestAppContext) {
    let (server, opened) = by_key(cx);
    server.state.kill_connections();
    wait_retrying(&opened, cx);
    click(&opened, cx, "stop-retrying");
    assert!(shown(&opened, cx, "ended"));
    let accepted = server.state.accepted.load(Ordering::SeqCst);
    let mut turns = 0;
    wait(&opened, cx, "ten seconds", |_, _| {
        turns += 1;
        turns > 500
    });
    assert_eq!(server.state.accepted.load(Ordering::SeqCst), accepted);

    // By hand, and at once, from the bar of the countdown.
    click(&opened, cx, "reconnect");
    wait_live(&opened, cx, 0);
    server.state.kill_connections();
    wait_retrying(&opened, cx);
    click(&opened, cx, "reconnect");
    wait_live(&opened, cx, 0);

    // Switched off in the settings, also while it counts.
    server.state.kill_connections();
    wait_retrying(&opened, cx);
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            app.change_settings(|s| s.reconnect = false, window, cx)
        })
    });
    assert!(shown(&opened, cx, "ended"));
    click(&opened, cx, "reconnect");
    wait_live(&opened, cx, 0);
    server.state.kill_connections();
    wait(&opened, cx, "the loss", |opened, cx| {
        see(opened, cx, 0, |tab| !tab.is_live())
    });
    assert!(shown(&opened, cx, "ended"));
}

#[gpui_kit::test]
fn a_question_ends_the_quiet_attempts(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let opened = open(cx, vec![server_host(&box_id(), "Коробка", &server)]);
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    server.state.kill_connections();
    wait_retrying(&opened, cx);
    // The password was not kept: the person is asked, once.
    wait_for_password_question(&opened, cx, 0);
    assert!(shown(&opened, cx, "ask-secret"));
    assert!(!see(&opened, cx, 0, |tab| tab.is_retrying()));
    crate::session_tests::type_password(&opened, cx, 0);
    wait(&opened, cx, "the mark", |opened, cx| {
        screen(opened, cx, 0).contains("Подключился снова")
    });

    // The host leads elsewhere now: nobody connects there without the person.
    server.state.kill_connections();
    wait_retrying(&opened, cx);
    let tab = tab(&opened, cx, 0);
    let accepted = server.state.accepted.load(Ordering::SeqCst);
    opened.in_window(cx, |window, cx| {
        tab.update(cx, |tab, cx| {
            tab.host.user = "other".into();
            tab.hurry(window, cx);
        });
        window.render_frame(cx);
    });
    assert!(shown(&opened, cx, "ended"));
    assert_eq!(server.state.accepted.load(Ordering::SeqCst), accepted);
}
