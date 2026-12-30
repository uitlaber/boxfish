//! UI tests of tabs, the connection screen and the session, against an SSH
//! server inside the test process. Nothing here touches the real `~/.ssh`, the
//! SSH agent or the credential store.

#[path = "../../core/tests/common/mod.rs"]
pub mod common;

use crate::{
    session::{Ask, Phase, SessionTab},
    tests::{Opened, host, keys, open},
};
use boxfish_core::{
    model::{AuthMethod, Environment, Host},
    ssh::{self, HostKeyKind, SecretKind, SshError, known_hosts},
};
use common::{CODE, Interactive, ServerOptions, TestServer, USER, new_key};
use gpui_kit::{
    Entity, Focusable as _, MouseButton, TestAppContext,
    test::{ClickOptions, TestWindowExt as _},
};
use russh::{
    MethodKind,
    keys::{Algorithm, EcdsaCurve},
};
use std::{path::PathBuf, sync::atomic::Ordering, time::Duration};

const PASSWORD: &str = "correct horse";

pub fn server_host(id: &str, name: &str, server: &TestServer) -> Host {
    let mut host = host(id, name, "127.0.0.1", "");
    host.user = USER.into();
    host.port = server.port;
    host.auth = AuthMethod::Password;
    host
}

/// Lets the SSH threads and the window work until `done` holds.
pub fn wait(
    opened: &Opened,
    cx: &mut TestAppContext,
    what: &str,
    mut done: impl FnMut(&Opened, &mut TestAppContext) -> bool,
) {
    for _ in 0..2000 {
        cx.executor().advance_clock(Duration::from_millis(20));
        cx.run_until_parked();
        if done(opened, cx) {
            opened.in_window(cx, |window, cx| window.render_frame(cx));
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out waiting for {what}");
}

fn known_hosts_path(opened: &Opened) -> PathBuf {
    opened.dir.path().join("ssh").join("known_hosts")
}

pub fn tab(opened: &Opened, cx: &mut TestAppContext, at: usize) -> Entity<SessionTab> {
    opened.read(cx, |app| app.tabs[at].clone())
}

pub fn tabs(opened: &Opened, cx: &mut TestAppContext) -> (usize, Option<usize>) {
    opened.read(cx, |app| (app.tabs.len(), app.current))
}

pub fn see<R>(
    opened: &Opened,
    cx: &mut TestAppContext,
    at: usize,
    read: impl FnOnce(&SessionTab) -> R,
) -> R {
    tab(opened, cx, at).read_with(cx, |tab, _| read(tab))
}

pub fn screen(opened: &Opened, cx: &mut TestAppContext, at: usize) -> String {
    tab(opened, cx, at).read_with(cx, |tab, cx| tab.terminal.read(cx).screen_text())
}

fn wait_for_key_question(opened: &Opened, cx: &mut TestAppContext, at: usize) {
    wait(opened, cx, "the host key question", |opened, cx| {
        see(opened, cx, at, |tab| {
            matches!(tab.ask, Some(Ask::HostKey(_)))
        })
    });
}

pub fn wait_for_password_question(opened: &Opened, cx: &mut TestAppContext, at: usize) {
    wait(opened, cx, "the password question", |opened, cx| {
        see(opened, cx, at, |tab| {
            matches!(tab.ask, Some(Ask::Secret(_)))
        })
    });
}

pub fn wait_live(opened: &Opened, cx: &mut TestAppContext, at: usize) {
    wait(opened, cx, "the shell", |opened, cx| {
        see(opened, cx, at, |tab| tab.is_live())
    });
}

pub fn connect(opened: &Opened, cx: &mut TestAppContext, id: &str) -> usize {
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.connect_to(id, window, cx));
        window.render_frame(cx);
    });
    tabs(opened, cx).0 - 1
}

/// Trusts the new key and logs in with the password.
pub fn log_in(opened: &Opened, cx: &mut TestAppContext, at: usize) {
    wait_for_key_question(opened, cx, at);
    opened.in_window(cx, |window, cx| window.click("trust-key", cx));
    type_password(opened, cx, at);
}

pub fn type_password(opened: &Opened, cx: &mut TestAppContext, at: usize) {
    wait_for_password_question(opened, cx, at);
    opened.in_window(cx, |window, cx| {
        window.input(PASSWORD, cx);
        window.press("enter", cx);
    });
    wait_live(opened, cx, at);
}

pub fn type_line(opened: &Opened, cx: &mut TestAppContext, text: &str) {
    opened.in_window(cx, |window, cx| {
        window.input(text, cx);
        // The toy shell of the test server ends a line at LF, which is Ctrl+J.
        window.press("ctrl-j", cx);
    });
}

#[gpui_kit::test]
fn full_path_from_a_new_key_to_exit(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let opened = open(cx, vec![server_host("box1", "Коробка", &server)]);

    // Enter in the host list connects.
    opened.in_window(cx, |window, cx| window.press("enter", cx));
    assert_eq!(tabs(&opened, cx), (1, Some(0)));
    wait_for_key_question(&opened, cx, 0);
    opened.in_window(cx, |window, cx| {
        assert!(window.try_find("ask-host-key").is_some());
        assert_eq!(window.find("tab-0").label(), Some("Коробка, подключается"));
        // The button that trusts a server never has the focus by itself, so
        // a stray Enter changes nothing.
        assert_ne!(window.find("trust-key").focused(), Some(true));
        window.press("enter", cx);
    });
    cx.run_until_parked();
    assert!(see(&opened, cx, 0, |tab| matches!(
        &tab.ask,
        Some(Ask::HostKey(prompt)) if prompt.kind == HostKeyKind::New
    )));
    assert!(!known_hosts_path(&opened).exists());

    opened.in_window(cx, |window, cx| window.click("trust-key", cx));
    wait_for_password_question(&opened, cx, 0);
    let recorded = std::fs::read_to_string(known_hosts_path(&opened)).unwrap();
    assert!(recorded.contains(&format!("[127.0.0.1]:{} ssh-ed25519 ", server.port)));

    // A wrong password is asked again; the field keeps nothing of it.
    opened.in_window(cx, |window, cx| {
        assert_eq!(window.find("secret").focused(), Some(true));
        assert!(window.try_find("secret-wrong").is_none());
        window.input("not it", cx);
        window.press("enter", cx);
    });
    assert_eq!(
        tab(&opened, cx, 0).read_with(cx, |tab, cx| tab.typed_secret(cx)),
        ""
    );
    wait(&opened, cx, "the second password question", |opened, cx| {
        see(opened, cx, 0, |tab| {
            matches!(&tab.ask, Some(Ask::Secret(prompt))
                if prompt.retry && prompt.kind == SecretKind::Password)
        })
    });
    opened.in_window(cx, |window, cx| {
        assert!(window.try_find("secret-wrong").is_some());
        assert_eq!(window.find("secret").focused(), Some(true));
        window.input(PASSWORD, cx);
        window.press("enter", cx);
    });
    wait_live(&opened, cx, 0);

    // The shell is on the screen and the keyboard is in it.
    wait(&opened, cx, "the greeting", |opened, cx| {
        screen(opened, cx, 0).contains("ready")
    });
    let terminal = see(&opened, cx, 0, |tab| tab.terminal.clone());
    opened.in_window(cx, |window, cx| {
        assert_eq!(window.find("tab-0").label(), Some("Коробка, подключён"));
        assert!(window.try_find("connect-screen").is_none());
        assert!(terminal.focus_handle(cx).is_focused(window));
    });
    type_line(&opened, cx, "hello over ssh");
    wait(&opened, cx, "the echo", |opened, cx| {
        screen(opened, cx, 0).contains("hello over ssh")
    });

    // The host remembers the connection and the system of the server.
    wait(&opened, cx, "the system of the server", |opened, cx| {
        opened.read(cx, |app| app.selected_host().unwrap().os.is_some())
    });
    let saved = opened.read(cx, |app| app.selected_host().cloned()).unwrap();
    assert_eq!(saved.os.unwrap().id, "ubuntu");
    assert!(saved.last_used.is_some());
    assert!(opened.saved(cx, "hosts.json").contains("Ubuntu 24.04 LTS"));

    // The shell ends: the output stays, the exit code is shown, the
    // connection is released.
    type_line(&opened, cx, "exit 3");
    wait(&opened, cx, "the end of the shell", |opened, cx| {
        see(opened, cx, 0, |tab| matches!(tab.phase, Phase::Ended(None)))
    });
    assert_eq!(
        see(&opened, cx, 0, |tab| tab.exit.clone()),
        Some((Some(3), None))
    );
    opened.in_window(cx, |window, cx| {
        assert!(window.try_find("ended").is_some());
        assert_eq!(window.find("tab-0").label(), Some("Коробка, отключён"));
        let _ = cx;
    });
    assert!(screen(&opened, cx, 0).contains("hello over ssh"));
    wait(&opened, cx, "the connection to close", |_, _| {
        ssh::active("box1").is_none()
    });

    // Again in the same tab: the key is known now, the password was not kept.
    opened.in_window(cx, |window, cx| window.click("reconnect", cx));
    type_password(&opened, cx, 0);
    assert_eq!(tabs(&opened, cx), (1, Some(0)));
    assert!(screen(&opened, cx, 0).contains("hello over ssh"));
    assert_eq!(server.state.accepted.load(Ordering::SeqCst), 2);
}

#[gpui_kit::test]
fn tabs_share_a_connection_and_obey_the_keys(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let other = TestServer::start(ServerOptions::default());
    let opened = open(cx, vec![server_host("box2", "Коробка", &server)]);

    // The button of the host panel.
    opened.in_window(cx, |window, cx| window.click("connect", cx));
    log_in(&opened, cx, 0);

    // A double click on the host opens a second shell on the same connection.
    opened.in_window(cx, |window, cx| {
        window.click("home", cx);
        window.double_click("host-box2", cx);
    });
    assert_eq!(tabs(&opened, cx), (2, Some(1)));
    wait_live(&opened, cx, 1);
    assert_eq!(server.state.accepted.load(Ordering::SeqCst), 1);
    assert!(see(&opened, cx, 1, |tab| tab.ask.is_none()));

    // Closing the window with several live shells asks first.
    let app = opened.app.clone();
    let may_close = opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.may_close_window(window, cx))
    });
    assert!(!may_close);
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("cancel", cx);
    });
    cx.run_until_parked();

    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.press("ctrl-tab", cx);
    });
    assert_eq!(tabs(&opened, cx), (2, Some(0)));
    opened.in_window(cx, |window, cx| window.press("ctrl-shift-tab", cx));
    assert_eq!(tabs(&opened, cx), (2, Some(1)));
    opened.in_window(cx, |window, cx| window.click("tab-0", cx));
    assert_eq!(tabs(&opened, cx), (2, Some(0)));

    // In a terminal Ctrl+W and Ctrl+K go to the server.
    opened.in_window(cx, |window, cx| {
        window.press("ctrl-w", cx);
        window.press("ctrl-k", cx);
    });
    cx.run_until_parked();
    assert_eq!(tabs(&opened, cx), (2, Some(0)));
    assert!(opened.read(cx, |app| app.switcher.is_none()));
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("ok").is_none());
    });

    // Ctrl+Shift+W closes; a live shell asks first.
    opened.in_window(cx, |window, cx| {
        window.press(keys("cmd-w", "ctrl-shift-w"), cx)
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("cancel", cx);
    });
    cx.run_until_parked();
    assert_eq!(tabs(&opened, cx).0, 2);
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.press(keys("cmd-w", "ctrl-shift-w"), cx);
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    });
    cx.run_until_parked();
    assert_eq!(tabs(&opened, cx), (1, Some(0)));
    // The other tab still holds the connection.
    assert!(ssh::active("box2").is_some_and(|session| session.is_alive()));
    // One live shell is enough to ask before the window closes.
    // The dialog before it gives the focus back a moment after it closes.
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| window.render_frame(cx));
    assert!(!may_close_now(&opened, cx));
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("cancel", cx);
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(tabs(&opened, cx), (1, Some(0)));

    // Ctrl+Shift+K: the quick picker. A typed target connects at once.
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.press(keys("cmd-k", "ctrl-shift-k"), cx);
        assert_eq!(window.find("switcher-input").focused(), Some(true));
        assert!(window.try_find("pick-box2").is_some());
        window.input(&format!("{USER}@127.0.0.1:{}", other.port), cx);
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("pick-box2").is_none());
        assert!(window.try_find("switcher-empty").is_some());
        window.press("enter", cx);
    });
    assert_eq!(tabs(&opened, cx), (2, Some(1)));
    assert!(opened.read(cx, |app| app.switcher.is_none()));
    let typed = see(&opened, cx, 1, |tab| tab.host.clone());
    assert_eq!(typed.target(), format!("{USER}@127.0.0.1:{}", other.port));
    assert_eq!(
        opened.read(cx, |app| app.store.as_ref().unwrap().hosts.len()),
        2
    );
    wait_for_key_question(&opened, cx, 1);

    // The picker leads to an open tab instead of connecting twice.
    opened.in_window(cx, |window, cx| {
        window.press(keys("cmd-k", "ctrl-k"), cx);
        window.input("Короб", cx);
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.press("enter", cx);
    });
    assert_eq!(tabs(&opened, cx), (2, Some(0)));
    opened.in_window(cx, |window, cx| {
        window.click("new-tab", cx);
        assert!(window.try_find("switcher").is_some());
        window.press("escape", cx);
        assert!(window.try_find("switcher").is_none());
    });

    // A tab that is not connected closes without a question: the middle
    // button, the cross and Ctrl+W outside a terminal.
    opened.in_window(cx, |window, cx| {
        window.click_with_options(
            "tab-1",
            ClickOptions::new().with_button(MouseButton::Middle),
            cx,
        );
    });
    assert_eq!(tabs(&opened, cx), (1, Some(0)));
    let id = typed.id.clone();
    connect(&opened, cx, &id);
    wait_for_key_question(&opened, cx, 1);
    opened.in_window(cx, |window, cx| window.press(keys("cmd-w", "ctrl-w"), cx));
    assert_eq!(tabs(&opened, cx), (1, Some(0)));
    connect(&opened, cx, &id);
    opened.in_window(cx, |window, cx| window.click("tab-close-1", cx));
    assert_eq!(tabs(&opened, cx), (1, Some(0)));

    // The last tab of the host lets the connection go.
    opened.in_window(cx, |window, cx| window.click("tab-close-0", cx));
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    });
    cx.run_until_parked();
    assert_eq!(tabs(&opened, cx), (0, None));
    wait(&opened, cx, "the connection to close", |_, _| {
        ssh::active("box2").is_none()
    });
    opened.in_window(cx, |window, cx| {
        assert_eq!(window.find("host-list").focused(), Some(true));
        let _ = cx;
    });
    // Nothing runs any more: the window closes at once.
    assert!(may_close_now(&opened, cx));
}

#[test]
fn the_mac_asks_about_quitting_and_the_rest_about_closing() {
    let words = crate::tabs::closing_words;
    if cfg!(target_os = "macos") {
        assert_eq!(words(1), ("Завершить Boxfish?".into(), "Завершить"));
        assert_eq!(
            words(2),
            ("Завершить Boxfish? Открыто оболочек: 2".into(), "Завершить")
        );
    } else {
        assert_eq!(words(1), ("Закрыть Boxfish?".into(), "Закрыть"));
        assert_eq!(
            words(2),
            ("Закрыть Boxfish? Открыто оболочек: 2".into(), "Закрыть всё")
        );
    }
}

fn may_close_now(opened: &Opened, cx: &mut TestAppContext) -> bool {
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.may_close_window(window, cx))
    })
}

#[gpui_kit::test]
fn refused_keys_have_no_way_around(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let opened = open(cx, vec![server_host("box3", "Коробка", &server)]);
    let path = known_hosts_path(&opened);
    let refused = |opened: &Opened, cx: &mut TestAppContext, at: usize| {
        wait(opened, cx, "the refusal", |opened, cx| {
            see(opened, cx, at, |tab| matches!(tab.phase, Phase::Failed(_)))
        });
        opened.in_window(cx, |window, cx| {
            assert!(window.try_find("failure").is_some());
            assert!(window.try_find("trust-key").is_none());
            // The log opens by itself when something went wrong.
            assert!(window.try_find("connect-log").is_some());
            assert_eq!(window.find("tab-0").label(), Some("Коробка, ошибка"));
            let _ = cx;
        });
        see(opened, cx, at, |tab| match &tab.phase {
            Phase::Failed(error) => error.clone(),
            _ => unreachable!(),
        })
    };

    // Another key is recorded for this server: the key has changed.
    let stranger = new_key(Algorithm::Ed25519);
    known_hosts::learn(&path, "127.0.0.1", server.port, stranger.public_key()).unwrap();
    let before = std::fs::read_to_string(&path).unwrap();
    connect(&opened, cx, "box3");
    assert!(matches!(
        refused(&opened, cx, 0),
        SshError::HostKeyChanged { .. }
    ));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);

    // Trying again in the same tab meets the same wall.
    opened.in_window(cx, |window, cx| window.click("connect-again", cx));
    assert!(see(&opened, cx, 0, |tab| matches!(
        tab.phase,
        Phase::Connecting
    )));
    assert!(matches!(
        refused(&opened, cx, 0),
        SshError::HostKeyChanged { .. }
    ));

    // The key of the server is revoked.
    let key = server.state.options.host_keys[0]
        .public_key()
        .to_openssh()
        .unwrap();
    std::fs::write(&path, format!("@revoked * {key}\n")).unwrap();
    opened.in_window(cx, |window, cx| window.click("connect-again", cx));
    assert!(matches!(
        refused(&opened, cx, 0),
        SshError::HostKeyRevoked { .. }
    ));

    // A file that cannot be read stops the connection too.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    opened.in_window(cx, |window, cx| window.click("connect-again", cx));
    assert!(matches!(refused(&opened, cx, 0), SshError::KnownHosts(_)));
    std::fs::remove_dir(&path).unwrap();

    // A key of another algorithm is a question, but not the one about a
    // new server.
    let ecdsa = new_key(Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP256,
    });
    known_hosts::learn(&path, "127.0.0.1", server.port, ecdsa.public_key()).unwrap();
    opened.in_window(cx, |window, cx| window.click("connect-again", cx));
    wait_for_key_question(&opened, cx, 0);
    assert!(see(&opened, cx, 0, |tab| matches!(
        &tab.ask,
        Some(Ask::HostKey(prompt))
            if prompt.kind == HostKeyKind::OtherAlgorithm { known: vec!["ecdsa-sha2-nistp256".into()] }
    )));
    opened.in_window(cx, |window, cx| {
        assert_ne!(window.find("trust-key").focused(), Some(true));
        // Cancel closes the tab and trusts nothing.
        window.click("ask-cancel", cx);
    });
    assert_eq!(tabs(&opened, cx), (0, None));
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("ssh-ed25519")
    );
}

#[gpui_kit::test]
fn failures_explain_themselves_and_two_factor_works(cx: &mut TestAppContext) {
    // A port nobody listens on.
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let server = TestServer::start(ServerOptions {
        interactive: Interactive::PasswordThenCode,
        methods: vec![MethodKind::KeyboardInteractive],
        ..ServerOptions::default()
    });
    let mut dead = server_host("dead", "Тишина", &server);
    dead.port = closed;
    let mut keyed = server_host("keyed", "Ключник", &server);
    keyed.auth = AuthMethod::Key;
    let opened = open(cx, vec![dead, server_host("safe", "Сейф", &server), keyed]);

    connect(&opened, cx, "dead");
    opened.in_window(cx, |window, cx| {
        // While it connects the log is closed and can be opened.
        assert!(window.try_find("connect-log").is_none());
        assert!(window.try_find("cancel-connect").is_some());
        let _ = cx;
    });
    wait(&opened, cx, "the failure", |opened, cx| {
        see(opened, cx, 0, |tab| matches!(tab.phase, Phase::Failed(_)))
    });
    assert!(see(&opened, cx, 0, |tab| matches!(
        tab.phase,
        Phase::Failed(SshError::ConnectionRefused(_))
    )));
    opened.in_window(cx, |window, cx| {
        assert!(window.try_find("failure").is_some());
        assert!(window.try_find("connect-log").is_some());
        assert!(window.try_find("cancel-connect").is_none());
        window.click("toggle-log", cx);
        assert!(window.try_find("connect-log").is_none());
        // The way to fix the host.
        window.click("host-settings", cx);
    });
    cx.run_until_parked();
    assert_eq!(tabs(&opened, cx), (1, None));
    assert_eq!(opened.selected(cx).as_deref(), Some("dead"));
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("host-address").focused(), Some(true));
    });

    // Password, then a one-time code, both asked by the server.
    let at = connect(&opened, cx, "safe");
    wait_for_key_question(&opened, cx, at);
    opened.in_window(cx, |window, cx| window.click("trust-key", cx));
    let question = |opened: &Opened, cx: &mut TestAppContext, text: &str| {
        wait(opened, cx, "a question of the server", |opened, cx| {
            see(
                opened,
                cx,
                at,
                |tab| matches!(&tab.ask, Some(Ask::Prompt(prompt)) if prompt.prompts[0].text.contains(text)),
            )
        });
        opened.in_window(cx, |window, cx| {
            assert_eq!(window.find("answer-0").focused(), Some(true));
            let _ = cx;
        });
    };
    // The password question of the server is the usual password field.
    wait_for_password_question(&opened, cx, at);
    opened.in_window(cx, |window, cx| {
        window.input(PASSWORD, cx);
        window.press("enter", cx);
    });
    question(&opened, cx, "Verification code");
    opened.in_window(cx, |window, cx| {
        window.input(CODE, cx);
        window.click("send-answers", cx);
    });
    wait_live(&opened, cx, at);

    // A host set up for keys on a server that wants a password offers the
    // way out right on the error.
    let at = connect(&opened, cx, "keyed");
    wait(&opened, cx, "the refusal of keys", |opened, cx| {
        see(opened, cx, at, |tab| matches!(tab.phase, Phase::Failed(_)))
    });
    opened.in_window(cx, |window, cx| window.click("use-password", cx));
    cx.run_until_parked();
    assert_eq!(
        opened.read(cx, |app| app
            .store
            .as_ref()
            .unwrap()
            .host("keyed")
            .unwrap()
            .auth),
        AuthMethod::Password
    );
    wait_for_password_question(&opened, cx, at);

    // Cancel while connecting closes the tab.
    let at = connect(&opened, cx, "dead");
    opened.in_window(cx, |window, cx| window.click("cancel-connect", cx));
    assert_eq!(tabs(&opened, cx).0, at);
}

#[gpui_kit::test]
fn an_edited_host_does_not_reuse_the_old_connection(cx: &mut TestAppContext) {
    let first = TestServer::start(ServerOptions::default());
    let second = TestServer::start(ServerOptions::default());
    let opened = open(cx, vec![server_host("box5", "Коробка", &first)]);
    connect(&opened, cx, "box5");
    log_in(&opened, cx, 0);
    let was = format!("{USER}@127.0.0.1:{}", first.port);
    opened.in_window(cx, |window, cx| {
        assert!(window.try_find("production-mark").is_none());
        let _ = cx;
    });

    // The host now points to another server and is marked as production.
    let app = opened.app.clone();
    let port = second.port;
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            let host = app.store.as_mut().unwrap().host_mut("box5").unwrap();
            host.port = port;
            host.name = "Касса".into();
            host.set_environment(Environment::Production);
            app.hosts_edited(cx);
        });
        window.render_frame(cx);
        // The open tab shows where it really is, under the new name, and the
        // warning appears at once.
        assert!(window.try_find("production-mark").is_some());
        assert_eq!(window.find("tab-0").label(), Some("Касса, подключён"));
    });
    assert_eq!(see(&opened, cx, 0, |tab| tab.linked.target()), was);
    assert_eq!(
        see(&opened, cx, 0, |tab| tab.host.target()),
        format!("{USER}@127.0.0.1:{}", second.port)
    );

    // A new tab goes to the new address instead of the open connection.
    let at = connect(&opened, cx, "box5");
    wait_for_key_question(&opened, cx, at);
    assert_eq!(second.state.accepted.load(Ordering::SeqCst), 1);
    opened.in_window(cx, |window, cx| window.click("trust-key", cx));
    type_password(&opened, cx, at);
    assert_eq!(
        see(&opened, cx, at, |tab| tab.linked.target()),
        format!("{USER}@127.0.0.1:{}", second.port)
    );
    assert_eq!(see(&opened, cx, 0, |tab| tab.linked.target()), was);
    assert!(see(&opened, cx, 0, |tab| tab.is_live()));
    assert_eq!(first.state.accepted.load(Ordering::SeqCst), 1);

    // The host points back: the older connection serves the next tab, though
    // the newest one leads elsewhere.
    let port = first.port;
    let app = opened.app.clone();
    opened.in_window(cx, |_, cx| {
        app.update(cx, |app, cx| {
            app.store.as_mut().unwrap().host_mut("box5").unwrap().port = port;
            app.hosts_edited(cx);
        })
    });
    let at = connect(&opened, cx, "box5");
    wait_live(&opened, cx, at);
    assert_eq!(see(&opened, cx, at, |tab| tab.linked.target()), was);
    assert_eq!(first.state.accepted.load(Ordering::SeqCst), 1);
    assert_eq!(second.state.accepted.load(Ordering::SeqCst), 1);
}

#[gpui_kit::test]
fn the_session_searches_pastes_floods_and_survives_a_cut(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let opened = open(cx, vec![server_host("box6", "Коробка", &server)]);
    connect(&opened, cx, "box6");
    log_in(&opened, cx, 0);
    let terminal = see(&opened, cx, 0, |tab| tab.terminal.clone());
    type_line(&opened, cx, "needle in a haystack");
    wait(&opened, cx, "the echo", |opened, cx| {
        screen(opened, cx, 0).matches("needle").count() >= 1
    });

    // Ctrl+Shift+F searches the terminal.
    opened.in_window(cx, |window, cx| {
        window.press(keys("cmd-f", "ctrl-shift-f"), cx);
        assert_eq!(window.find("terminal-search").focused(), Some(true));
        window.input("needle", cx);
    });
    cx.run_until_parked();
    assert!(terminal.read_with(cx, |terminal, _| terminal.search_status().total >= 1));
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.press("escape", cx);
        assert!(window.try_find("terminal-search").is_none());
        assert!(terminal.focus_handle(cx).is_focused(window));
    });

    // Several pasted lines ask first.
    opened.in_window(cx, |_, cx| {
        terminal.update(cx, |terminal, cx| {
            terminal.paste_text("first\nsecond\n", cx)
        })
    });
    cx.run_until_parked();
    assert!(!screen(&opened, cx, 0).contains("second"));
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    });
    cx.run_until_parked();
    // A paste ends its lines with CR; the toy shell answers at LF.
    opened.in_window(cx, |window, cx| window.press("ctrl-j", cx));
    wait(&opened, cx, "the pasted lines", |opened, cx| {
        screen(opened, cx, 0).contains("second")
    });

    // The theme and the font size reach an open terminal at once.
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            let store = app.store.as_mut().unwrap();
            store.settings.terminal_font_size = 17;
            let light = store
                .themes()
                .into_iter()
                .find(|theme| theme.id == "boxfish-light")
                .unwrap();
            store.select_theme(&light).unwrap();
            app.show_theme(window, cx);
        });
    });
    terminal.read_with(cx, |terminal, _| {
        assert_eq!(terminal.font_size(), 17.);
        assert!(!terminal.theme().is_dark());
    });

    // The line is cut: what was printed stays, the reason is shown, and the
    // same tab connects again.
    type_line(&opened, cx, "last words");
    wait(&opened, cx, "the echo", |opened, cx| {
        screen(opened, cx, 0).contains("last words")
    });
    server.state.kill_connections();
    wait(&opened, cx, "the cut to be noticed", |opened, cx| {
        see(opened, cx, 0, |tab| {
            matches!(tab.phase, Phase::Ended(Some(_)))
        })
    });
    opened.in_window(cx, |window, cx| {
        window.click("stop-retrying", cx);
        window.render_frame(cx);
        assert!(window.try_find("ended").is_some());
        assert!(window.try_find("connect-log").is_none());
        window.click("toggle-log", cx);
        window.render_frame(cx);
        assert!(window.try_find("connect-log").is_some());
    });
    see(&opened, cx, 0, |tab| {
        let Phase::Ended(Some(error)) = &tab.phase else {
            panic!("the tab must know why it ended");
        };
        // The log ends with what the person sees on the bar.
        assert_eq!(tab.log.last().unwrap().text, error.to_string());
    });
    opened.in_window(cx, |window, cx| window.click("reconnect", cx));
    assert!(screen(&opened, cx, 0).contains("last words"));
    type_password(&opened, cx, 0);
    assert!(screen(&opened, cx, 0).contains("last words"));

    // A flood from the server: the window keeps working and the output
    // waits on the server side, not in our memory.
    const FLOOD: u64 = 12 * 1024 * 1024;
    opened.in_window(cx, |_, cx| {
        terminal.update(cx, |terminal, cx| {
            // CAN ends any escape sequence left open by the binary pattern.
            terminal.input(
                format!("flood {FLOOD}\n\x18\rflood-finished\n").into_bytes(),
                cx,
            )
        })
    });
    let writer = terminal.read_with(cx, |terminal, _| terminal.writer());
    let mut most = 0;
    let mut frames = 0;
    let mut parsed = terminal.read_with(cx, |terminal, _| terminal.stats().bytes_parsed);
    let started = std::time::Instant::now();
    let mut advanced = started;
    loop {
        let now = std::time::Instant::now();
        assert!(
            now.duration_since(started) < Duration::from_secs(10),
            "timed out waiting for the flood: peak {most}, frames {frames}"
        );
        // advance_clock() also drains tasks; advance only the clock here.
        cx.dispatcher
            .scheduler()
            .clock()
            .advance(now.duration_since(advanced));
        advanced = now;
        // Unlike wait(), do not drain every ready task before observing output:
        // under load the whole flood can pass in a single run_until_parked().
        if !cx.executor().tick() {
            std::thread::yield_now();
        }
        most = most.max(writer.pending_bytes());
        let next = terminal.read_with(cx, |terminal, _| terminal.stats().bytes_parsed);
        if next != parsed {
            // Draw between parsed batches, not between arbitrary polling delays.
            opened.in_window(cx, |window, cx| window.render_frame(cx));
            frames += 1;
            parsed = next;
        }
        // Sent bytes can still be in SSH while the parser's queue is empty.
        // The echo following the flood proves the entire stream was parsed.
        if server.state.flood_sent.load(Ordering::SeqCst) >= FLOOD
            && writer.pending_bytes() == 0
            && screen(&opened, cx, 0).contains("flood-finished")
        {
            break;
        }
    }
    assert!(most < 4 * 1024 * 1024, "{most} bytes were waiting at once");
    assert!(frames > 1, "only {frames} frames during the flood");
    opened.in_window(cx, |window, cx| {
        window.press(keys("cmd-k", "ctrl-shift-k"), cx);
        assert!(window.try_find("switcher").is_some());
        window.press("escape", cx);
    });
}

#[gpui_kit::test]
fn the_status_bar_tells_how_busy_the_server_is(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let look = |busy: u64, idle: u64| {
        *server.state.stats.lock().unwrap() = format!(
            "cpu  {busy} 0 0 {idle} 0 0 0 0 0 0\nMemTotal: 16777216 kB\n\
             MemAvailable: 12582912 kB\nBOXFISH_DF\n/dev/sda1 100 91 9 91% /\n"
        );
    };
    look(100, 900);
    let opened = open(cx, vec![server_host("box", "Коробка", &server)]);
    let at = connect(&opened, cx, "box");
    log_in(&opened, cx, at);
    let label = |opened: &Opened, cx: &mut TestAppContext, id: &'static str| {
        opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            let found = window.try_find(id)?;
            found.label().map(|label| label.to_string())
        })
    };
    wait(&opened, cx, "the disk", |opened, cx| {
        label(opened, cx, "stats-disk").as_deref() == Some("Диск 91%")
    });
    assert_eq!(
        label(&opened, cx, "stats-memory").as_deref(),
        Some("Память 4 из 16 ГБ")
    );
    look(130, 970);
    wait(&opened, cx, "the processor", |opened, cx| {
        label(opened, cx, "stats-cpu").as_deref() == Some("ЦП 30%")
    });

    // A server that stops answering leaves no old numbers behind.
    server.state.stats.lock().unwrap().clear();
    wait(&opened, cx, "the numbers to go", |opened, cx| {
        label(opened, cx, "stats-disk").is_none()
    });
}

#[gpui_kit::test]
fn a_host_is_reached_through_the_one_chosen_in_its_form(cx: &mut TestAppContext) {
    let gate = TestServer::start(ServerOptions::default());
    let inner = TestServer::start(ServerOptions::default());
    let opened = open(
        cx,
        vec![
            server_host("via-gate", "gateway", &gate),
            server_host("via-inner", "inner", &inner),
        ],
    );
    let click = |opened: &Opened, cx: &mut TestAppContext, id: &'static str| {
        opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        });
        cx.run_until_parked();
    };
    let label = |opened: &Opened, cx: &mut TestAppContext| {
        opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window.find("host-via").label().unwrap().to_string()
        })
    };
    click(&opened, cx, "host-via-inner");
    assert_eq!(label(&opened, cx), "Подключаться через: Напрямую");
    click(&opened, cx, "host-via");
    // "Напрямую", then the only other host.
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.press("down", cx);
        window.press("down", cx);
        window.press("enter", cx);
    });
    cx.run_until_parked();
    assert_eq!(label(&opened, cx), "Подключаться через: gateway");
    assert!(
        opened
            .saved(cx, "hosts.json")
            .contains("\"via\": \"via-gate\"")
    );

    // Both servers ask, and each question names its server.
    let at = connect(&opened, cx, "via-inner");
    let title = |opened: &Opened, cx: &mut TestAppContext| {
        see(opened, cx, at, |tab| match &tab.ask {
            Some(Ask::HostKey(prompt)) => prompt.jump.as_ref().map(|jump| jump.name.clone()),
            Some(Ask::Secret(prompt)) => prompt.jump.as_ref().map(|jump| jump.name.clone()),
            _ => panic!("no question"),
        })
    };
    wait_for_key_question(&opened, cx, at);
    assert_eq!(title(&opened, cx).as_deref(), Some("gateway"));
    click(&opened, cx, "trust-key");
    wait_for_password_question(&opened, cx, at);
    assert_eq!(title(&opened, cx).as_deref(), Some("gateway"));
    opened.in_window(cx, |window, cx| {
        window.input(PASSWORD, cx);
        window.press("enter", cx);
    });
    wait_for_key_question(&opened, cx, at);
    assert_eq!(title(&opened, cx), None);
    click(&opened, cx, "trust-key");
    type_password(&opened, cx, at);

    // Without its server the host is refused, not reached directly.
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            app.store
                .as_mut()
                .unwrap()
                .hosts
                .retain(|host| host.id != "via-gate");
            app.hosts_edited(cx);
            let tab = app.tabs[0].clone();
            app.remove_tab(&tab, window, cx);
            app.show_tab(None, window, cx);
        });
    });
    let far = opened.read(cx, |app| app.store.as_ref().unwrap().hosts[0].clone());
    wait(&opened, cx, "the end of the connection", |_, _| {
        ssh::active_for(&far).is_none()
    });
    assert_eq!(label(&opened, cx), "Подключаться через: Сервер удалён");
    let accepted = inner.state.accepted.load(Ordering::SeqCst);
    let at = connect(&opened, cx, "via-inner");
    wait(&opened, cx, "the refusal", |opened, cx| {
        see(opened, cx, at, |tab| {
            matches!(tab.phase, Phase::Failed(SshError::NoJump))
        })
    });
    assert_eq!(inner.state.accepted.load(Ordering::SeqCst), accepted);
}

/// Sealing needs the system, which only Windows and macOS offer.
#[cfg(any(windows, target_os = "macos"))]
#[gpui_kit::test]
fn the_password_of_a_kept_key_is_remembered_under_the_key(cx: &mut TestAppContext) {
    use boxfish_core::{kept::KeptKeys, secrets::Secret, ssh::SecretText};
    use common::store::{FakeStore, Mood};
    use russh::keys::ssh_key::LineEnding;

    let data = tempfile::tempdir().unwrap();
    let keys = KeptKeys::new(data.path());
    let key = new_key(russh::keys::Algorithm::Ed25519);
    let server = TestServer::start(ServerOptions {
        authorized: vec![key.public_key().clone()],
        ..ServerOptions::default()
    });
    let mut rng = russh::keys::key::safe_rng();
    let locked = key.encrypt(&mut rng, "open sesame").unwrap();
    let text = SecretText::from(locked.to_openssh(LineEnding::LF).unwrap().as_str());
    let word = SecretText::from("open sesame");
    let id = keys.add("Work", &text, Some(&word), None).unwrap().key.id;
    let mut host = server_host("kept-host", "Kept", &server);
    host.auth = AuthMethod::Key;
    host.key_id = Some(id.clone());

    let opened = open(cx, vec![host]);
    let store = FakeStore::new(Mood::Answers);
    let app = opened.app.clone();
    let env_store = store.clone();
    opened.in_window(cx, |_, cx| {
        app.update(cx, |app, _| {
            app.connect_env.secrets = Some(env_store);
            app.connect_env.keys = Some(keys);
        })
    });
    let at = connect(&opened, cx, "kept-host");
    wait_for_key_question(&opened, cx, at);
    opened.in_window(cx, |window, cx| window.click("trust-key", cx));
    wait(&opened, cx, "the password of the key", |opened, cx| {
        see(opened, cx, at, |tab| {
            matches!(tab.ask, Some(Ask::Secret(_)))
        })
    });
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("remember", cx);
        window.render_frame(cx);
        window.input("open sesame", cx);
        window.press("enter", cx);
    });
    wait_live(&opened, cx, at);
    wait(&opened, cx, "the saved password", |_, _| {
        store.kept(&id, Secret::Passphrase).is_some()
    });
    assert_eq!(store.kept("kept-host", Secret::Passphrase), None);
}
