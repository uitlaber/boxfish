//! The window while the store of secrets asks the person, as the Keychain of
//! macOS does. The store of these tests fails a call made on the window's
//! thread, so whatever passes here holds the window up nowhere.

use crate::{
    session::Phase,
    session_tests::{
        common::{
            ServerOptions, TestServer,
            store::{FakeStore, Mood},
        },
        connect, log_in, see, server_host, wait, wait_for_password_question, wait_live,
    },
    tests::{Opened, open},
};
use boxfish_core::secrets::{Secret, waits_text};
use gpui_kit::{SharedString, TestAppContext, test::TestWindowExt as _};
use std::sync::{Arc, atomic::Ordering::SeqCst};

const PASSWORD: &str = "correct horse";

/// Two hosts, the first of them on the card, over this store.
fn ready(cx: &mut TestAppContext, server: &TestServer, store: &Arc<FakeStore>) -> Opened {
    let hosts = [("one", "А первый"), ("two", "Б второй")]
        .map(|(id, name)| server_host(id, name, server))
        .to_vec();
    let opened = open(cx, hosts);
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            app.connect_env.secrets = Some(store.clone());
            app.select(None, window, cx);
            app.select(Some("one".into()), window, cx);
        })
    });
    opened
}

fn select(opened: &Opened, cx: &mut TestAppContext, id: &str) {
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.select(Some(id.into()), window, cx));
    });
}

fn shown(opened: &Opened, cx: &mut TestAppContext, id: &'static str) -> bool {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.try_find(id).is_some()
    })
}

fn appears(opened: &Opened, cx: &mut TestAppContext, id: &'static str) {
    wait(opened, cx, id, |opened, cx| shown(opened, cx, id));
}

fn click(opened: &Opened, cx: &mut TestAppContext, id: &'static str) {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click(SharedString::from(id), cx);
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn the_card_waits_for_the_store_and_the_window_does_not(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let store = FakeStore::new(Mood::Silent).with("one", Secret::Password, PASSWORD);
    let opened = ready(cx, &server, &store);
    appears(&opened, cx, "secret-busy");
    assert!(!shown(&opened, cx, "host-password"));

    // The answer about one host says nothing about another.
    select(&opened, cx, "two");
    store.turn(Mood::Answers);
    appears(&opened, cx, "host-password");
    assert!(!shown(&opened, cx, "password-saved"));
    select(&opened, cx, "one");
    appears(&opened, cx, "password-saved");
    // Showing a host never reads its password: that would ask the person.
    let calls = store.calls();
    assert!(
        calls.iter().all(|call| call.starts_with("has ")),
        "{calls:?}"
    );

    // A save goes on when another host is shown, and stays with its own.
    select(&opened, cx, "two");
    appears(&opened, cx, "host-password");
    opened.replace_text(cx, "host-password", "of the second");
    store.turn(Mood::Silent);
    click(&opened, cx, "save-password");
    appears(&opened, cx, "secret-busy");
    select(&opened, cx, "one");
    store.turn(Mood::Answers);
    wait(&opened, cx, "the save", |_, _| {
        store.kept("two", Secret::Password).is_some()
    });
    assert_eq!(
        store.kept("two", Secret::Password).unwrap(),
        "of the second"
    );
    assert_eq!(store.kept("one", Secret::Password).unwrap(), PASSWORD);

    // A refusal deletes nothing and is said.
    appears(&opened, cx, "password-saved");
    store.turn(Mood::Refuses);
    click(&opened, cx, "delete-password");
    wait(&opened, cx, "the refusal", |opened, cx| {
        opened.read(cx, |app| app.problem.is_some())
    });
    assert!(shown(&opened, cx, "password-saved"));

    // Nor does removing the host wait.
    store.turn(Mood::Silent);
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.delete_host("one", window, cx));
    });
    assert_eq!(
        opened.read(cx, |app| app.store.as_ref().unwrap().hosts.len()),
        1
    );
    store.turn(Mood::Answers);
    wait(&opened, cx, "the entry to go", |_, _| {
        store.kept("one", Secret::Password).is_none()
    });
}

#[gpui_kit::test]
fn a_tab_says_that_the_store_asks_and_goes_on_by_itself(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let store = FakeStore::new(Mood::Answers);
    let opened = ready(cx, &server, &store);
    // Signing in with "remember", while the store is slow to save.
    let at = connect(&opened, cx, "one");
    crate::session_tests::tab(&opened, cx, at).update(cx, |tab, _| tab.remember = true);
    store.turn(Mood::Answers);
    wait(&opened, cx, "the key question", |opened, cx| {
        see(opened, cx, at, |tab| tab.ask.is_some())
    });
    store.turn(Mood::Silent);
    log_in(&opened, cx, at);
    assert_eq!(store.kept("one", Secret::Password), None);
    store.turn(Mood::Answers);
    wait(&opened, cx, "the save", |_, _| {
        store.kept("one", Secret::Password).as_deref() == Some(PASSWORD)
    });
    let close = |cx: &mut TestAppContext| {
        click(&opened, cx, "tab-close-0");
        if shown(&opened, cx, "ok") {
            click(&opened, cx, "ok");
        }
        wait(&opened, cx, "the tab to close", |opened, cx| {
            opened.read(cx, |app| app.tabs.is_empty())
        });
    };
    close(cx);
    appears(&opened, cx, "password-saved");

    // The next time the store asks before anything is sent.
    let accepted = server.state.accepted.load(SeqCst);
    store.turn(Mood::Silent);
    let at = connect(&opened, cx, "one");
    appears(&opened, cx, "connect-store");
    assert!(see(&opened, cx, at, |tab| {
        matches!(tab.phase, Phase::Connecting)
            && tab.log.iter().any(|line| line.text == waits_text())
    }));
    assert_eq!(server.state.accepted.load(SeqCst), accepted);
    store.turn(Mood::Answers);
    wait_live(&opened, cx, at);
    close(cx);

    // Refused: the password can still be typed.
    store.turn(Mood::Refuses);
    let at = connect(&opened, cx, "one");
    wait_for_password_question(&opened, cx, at);
}
