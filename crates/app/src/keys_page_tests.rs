//! UI tests of the kept keys: the page, its dialogs, installing on a host and
//! the choice on the host card. The store of passwords is a fake, the keys lie
//! in the data folder of the test. Sealing needs the system.
#![cfg(any(windows, target_os = "macos"))]

use crate::{
    app::View,
    keys_dialogs::{self, Source},
    session_tests::{
        common::{ServerOptions, TestServer, local_sh, new_key, store},
        connect, server_host, type_password, wait, wait_live,
    },
    tests::{Opened, host, open},
};
use boxfish_core::{
    kept::{KeptKey, KeptKeys},
    model::{AuthMethod, Environment, Host},
    secrets::{Secret, Store as _},
    ssh::SecretText,
};
use gpui_kit::{TestAppContext, px, size, test::TestWindowExt as _};
use russh::keys::{Algorithm, ssh_key::LineEnding};
use std::{sync::Arc, time::Duration};
use store::{FakeStore, Mood};

const WORD: &str = "open sesame";

fn secret(text: &str) -> SecretText {
    SecretText::from(text)
}

/// The text of a new Ed25519 key.
fn key_text(comment: &str, password: Option<&str>) -> String {
    let mut key = new_key(Algorithm::Ed25519);
    key.set_comment(comment);
    if let Some(password) = password {
        key = key
            .encrypt(&mut russh::keys::key::safe_rng(), password)
            .unwrap();
    }
    key.to_openssh(LineEnding::LF).unwrap().to_string()
}

struct Stage {
    opened: Opened,
    keys: KeptKeys,
    store: Arc<FakeStore>,
}

/// The window with a key store of its own and a fake store of passwords.
fn stage(cx: &mut TestAppContext, hosts: Vec<Host>) -> Stage {
    stage_in(cx, hosts, FakeStore::new(Mood::Answers))
}

fn stage_in(cx: &mut TestAppContext, hosts: Vec<Host>, store: Arc<FakeStore>) -> Stage {
    let opened = open(cx, hosts);
    let keys = KeptKeys::new(opened.dir.path());
    let app = opened.app.clone();
    let (given, passwords) = (keys.clone(), store.clone());
    opened.in_window(cx, |_, cx| {
        app.update(cx, |app, _| {
            app.connect_env.keys = Some(given);
            app.connect_env.secrets = Some(passwords);
        })
    });
    Stage {
        opened,
        keys,
        store,
    }
}

impl Stage {
    fn add(&self, name: &str, password: Option<&str>) -> KeptKey {
        let text = secret(&key_text(name, password));
        let password = password.map(secret);
        self.keys
            .add(name, &text, password.as_ref(), None)
            .unwrap()
            .key
    }

    fn click(&self, cx: &mut TestAppContext, id: &str) {
        let id = id.to_string();
        self.opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window.click(gpui_kit::SharedString::from(id), cx);
        });
        cx.run_until_parked();
    }

    fn shows(&self, cx: &mut TestAppContext, id: &str) -> bool {
        let id = gpui_kit::SharedString::from(id.to_string());
        self.opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window.try_find(id).is_some()
        })
    }

    fn label(&self, cx: &mut TestAppContext, id: &str) -> Option<String> {
        let id = gpui_kit::SharedString::from(id.to_string());
        self.opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window
                .try_find(id)
                .and_then(|found| found.label().map(str::to_string))
        })
    }

    fn until(&self, cx: &mut TestAppContext, id: &str) {
        wait(&self.opened, cx, id, |_, cx| self.shows(cx, id));
    }

    fn until_says(&self, cx: &mut TestAppContext, id: &str, part: &str) {
        wait(&self.opened, cx, part, |_, cx| {
            self.label(cx, id).is_some_and(|label| label.contains(part))
        });
    }

    /// The page, once the list has been read.
    fn page(&self, cx: &mut TestAppContext) {
        self.click(cx, "nav-keys");
        wait(&self.opened, cx, "the list of keys", |opened, cx| {
            opened.read(cx, |app| app.keys.listing.is_some())
        });
    }

    fn kept(&self) -> Vec<KeptKey> {
        self.keys.list().unwrap().keys
    }

    fn selected(&self, cx: &mut TestAppContext) -> Option<String> {
        self.opened.read(cx, |app| app.keys.selected.clone())
    }

    fn dialog(&self, cx: &mut TestAppContext, source: Source) {
        let app = self.opened.app.clone();
        self.opened.in_window(cx, |window, cx| {
            app.update(cx, |app, cx| {
                keys_dialogs::add_key(app, source, None, window, cx)
            })
        });
        cx.run_until_parked();
    }

    fn type_in(&self, cx: &mut TestAppContext, id: &str, text: &str) {
        self.click(cx, id);
        self.opened
            .in_window(cx, |window, cx| window.input(text, cx));
        cx.run_until_parked();
    }

    fn form_gone(&self, cx: &mut TestAppContext) -> bool {
        self.opened
            .read(cx, |app| app.keys.form.upgrade().is_none())
    }

    fn host(&self, cx: &mut TestAppContext, id: &str) -> Host {
        self.opened.read(cx, |app| {
            app.store.as_ref().unwrap().host(id).unwrap().clone()
        })
    }

    /// Saves a password for the key behind the back of both cards.
    fn saved_elsewhere(&self, id: &str) {
        // The fake store refuses the thread of the window.
        let (store, id) = (self.store.clone(), id.to_string());
        std::thread::spawn(move || store.set(&id, Secret::Passphrase, "elsewhere").unwrap())
            .join()
            .unwrap();
    }

    /// Chooses the line of an open menu, counted from one.
    fn choose(&self, cx: &mut TestAppContext, button: &str, line: usize) {
        self.click(cx, button);
        self.opened.in_window(cx, |window, cx| {
            for _ in 0..line {
                window.press("down", cx);
            }
            window.press("enter", cx);
        });
        cx.run_until_parked();
    }
}

fn hosts() -> Vec<Host> {
    vec![
        host("web", "Витрина", "web.example.com", ""),
        host("db", "База", "db.example.com", ""),
    ]
}

#[gpui_kit::test]
fn an_empty_page_explains_and_offers_to_add(cx: &mut TestAppContext) {
    let stage = stage(cx, hosts());
    stage.page(cx);
    assert!(stage.shows(cx, "keys-about"));
    assert!(!stage.shows(cx, "key-card"));
    // The same three ways as under the button of the toolbar.
    stage.choose(cx, "add-first-key", 3);
    assert!(stage.shows(cx, "key-create"));
}

#[gpui_kit::test]
fn the_list_says_where_a_key_is_used_and_finds_it(cx: &mut TestAppContext) {
    let stage = stage(cx, hosts());
    let work = stage.add("Work", None);
    let home = stage.add("Home", None);
    std::fs::write(stage.opened.dir.path().join("keys/broken.json"), "{").unwrap();
    let id = work.id.clone();
    let app = stage.opened.app.clone();
    stage.opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.use_key("web", &id, window, cx))
    });
    stage.page(cx);

    // By name: the first one is chosen.
    assert_eq!(stage.selected(cx).as_ref(), Some(&home.id));
    let row = |key: &KeptKey| format!("row-{}", key.id);
    assert_eq!(
        stage.label(cx, &row(&home)).unwrap(),
        "Home, Ed25519, не используется"
    );
    assert_eq!(
        stage.label(cx, &row(&work)).unwrap(),
        "Work, Ed25519, 1 хост"
    );
    let damaged = stage.label(cx, "damaged-keys").unwrap();
    assert!(damaged.contains("keys/broken.damaged-"), "{damaged}");
    assert!(stage.shows(cx, "key-unused"));
    assert!(stage.shows(cx, "backup-hint"));
    assert_eq!(
        stage.label(cx, "public-key").as_deref(),
        Some(&*home.public_line())
    );

    stage.opened.replace_text(cx, "key-search", "wor");
    assert!(!stage.shows(cx, &row(&home)));
    assert_eq!(stage.selected(cx).as_ref(), Some(&work.id));
    stage.opened.replace_text(cx, "key-search", "rsa");
    assert!(!stage.shows(cx, "key-card"));
    stage.opened.replace_text(cx, "key-search", "");

    stage.click(cx, &row(&home));
    stage.opened.in_window(cx, |window, cx| {
        window.press("down", cx);
    });
    cx.run_until_parked();
    assert_eq!(stage.selected(cx).as_ref(), Some(&work.id));
    stage.click(cx, "used-web");
    assert!(stage.opened.read(cx, |app| app.view == View::Hosts));
    assert_eq!(stage.opened.selected(cx).as_deref(), Some("web"));

    let found = stage
        .opened
        .app
        .read_with(cx, |app, cx| app.palette_found("ключи", cx));
    assert!(found.iter().any(|found| found.id == "pick-page-Ключи"));

    // In a narrow window the card stands under the list.
    stage.page(cx);
    cx.simulate_window_resize(stage.opened.window.into(), size(px(720.), px(640.)));
    cx.run_until_parked();
    assert!(stage.shows(cx, &row(&work)));
    let below = stage.opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.find("key-card").bounds().top() >= window.find("key-list").bounds().bottom()
    });
    assert!(below);
    // The public line takes the whole width: two rows at most, not one for
    // every thirty letters.
    let height = stage.opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.find("public-key").bounds().size.height
    });
    assert!(height < px(60.), "{height:?}");
}

#[gpui_kit::test]
fn the_card_renames_copies_and_saves(cx: &mut TestAppContext) {
    let stage = stage(cx, hosts());
    let key = stage.add("Work", None);
    stage.page(cx);

    stage.opened.replace_text(cx, "key-name", "Рабочий");
    stage.opened.in_window(cx, |window, cx| {
        window.press("enter", cx);
    });
    wait(&stage.opened, cx, "the new name", |_, _| {
        stage.kept()[0].name == "Рабочий"
    });

    stage.click(cx, "copy-public-key");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied, Some(stage.kept()[0].public_line()));
    assert_eq!(
        stage.label(cx, "copy-public-key").as_deref(),
        Some("Скопировано")
    );
    cx.executor().advance_clock(Duration::from_millis(2100));
    cx.run_until_parked();
    assert_eq!(
        stage.label(cx, "copy-public-key").as_deref(),
        Some("Копировать открытый ключ")
    );

    let to = stage.opened.dir.path().join("copy_of_key");
    stage.choose(cx, "key-more", 1);
    cx.simulate_new_path_selection(|_| Some(to.clone()));
    wait(&stage.opened, cx, "the file", |_, _| {
        std::fs::read_to_string(&to).is_ok_and(|text| text.contains("PRIVATE KEY"))
    });
    assert_eq!(key.fingerprint, stage.kept()[0].fingerprint);
}

#[gpui_kit::test]
fn the_password_of_a_key_has_three_states(cx: &mut TestAppContext) {
    let stage = stage(cx, hosts());
    stage.add("Open", None);
    let locked = stage.add("Shut", Some(WORD));
    stage.page(cx);
    assert!(stage.shows(cx, "key-no-password"));

    stage.click(cx, &format!("row-{}", locked.id));
    stage.until(cx, "key-password-ask");
    stage.click(cx, "key-password-set");
    stage.type_in(cx, "key-password", "wrong");
    stage.click(cx, "key-password-save");
    wait(&stage.opened, cx, "the refusal", |opened, cx| {
        opened.read(cx, |app| app.problem.is_some())
    });
    assert_eq!(stage.store.kept(&locked.id, Secret::Passphrase), None);

    stage.opened.replace_text(cx, "key-password", WORD);
    stage.click(cx, "key-password-save");
    stage.until(cx, "key-password-saved");
    assert_eq!(
        stage.store.kept(&locked.id, Secret::Passphrase).as_deref(),
        Some(WORD)
    );
    stage.click(cx, "key-password-delete");
    stage.until(cx, "key-password-ask");
    assert_eq!(stage.store.kept(&locked.id, Secret::Passphrase), None);
}

#[gpui_kit::test]
fn deleting_asks_and_names_the_hosts(cx: &mut TestAppContext) {
    let stage = stage(cx, hosts());
    let key = stage.add("Work", None);
    let id = key.id.clone();
    let app = stage.opened.app.clone();
    stage.opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.use_key("web", &id, window, cx))
    });
    stage.page(cx);
    let row = format!("row-{}", key.id);
    let ask = |cx: &mut TestAppContext, answer: &str| {
        stage.click(cx, &row);
        stage
            .opened
            .in_window(cx, |window, cx| window.press("delete", cx));
        cx.run_until_parked();
        stage.click(cx, answer);
    };
    ask(cx, "cancel");
    assert_eq!(stage.kept().len(), 1);
    ask(cx, "ok");
    wait(&stage.opened, cx, "the key to go", |_, _| {
        stage.kept().is_empty()
    });
    // The host keeps pointing at it and says so.
    stage.click(cx, "nav-hosts");
    stage.until_says(cx, "host-key-choice", "Ключ удалён из Boxfish");
    assert_eq!(stage.host(cx, "web").key_id, Some(key.id));
}

#[gpui_kit::test]
fn a_pasted_key_is_looked_at_and_added(cx: &mut TestAppContext) {
    let stage = stage(cx, hosts());
    stage.page(cx);
    let text = key_text("deploy@laptop", None);
    stage.dialog(cx, Source::Paste);
    stage.type_in(cx, "key-text", "not a key");
    stage.until_says(cx, "key-status", "Это не закрытый ключ");
    stage.opened.replace_text(cx, "key-text", &text);
    stage.until_says(cx, "key-status", "Ed25519");
    stage.click(cx, "key-add");
    wait(&stage.opened, cx, "the dialog to close", |_, cx| {
        stage.form_gone(cx)
    });
    // Named after the comment of the key.
    assert_eq!(stage.kept()[0].name, "deploy@laptop");
    assert_eq!(stage.selected(cx), Some(stage.kept()[0].id.clone()));

    // Nothing of the text is left for the next dialog.
    stage.dialog(cx, Source::Paste);
    assert!(!stage.shows(cx, "key-status"));
    stage.type_in(cx, "key-text", &text);
    stage.type_in(cx, "new-key-name", "Другое имя");
    stage.click(cx, "key-add");
    wait(&stage.opened, cx, "the dialog to close", |_, cx| {
        stage.form_gone(cx)
    });
    assert_eq!(stage.kept().len(), 1);
    assert_eq!(stage.kept()[0].name, "deploy@laptop");
}

#[gpui_kit::test]
fn a_locked_file_needs_its_password(cx: &mut TestAppContext) {
    let stage = stage(cx, hosts());
    stage.page(cx);
    let path = stage.opened.dir.path().join("id_work");
    std::fs::write(&path, key_text("", Some(WORD))).unwrap();
    let app = stage.opened.app.clone();
    stage.opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            keys_dialogs::add_key_file(app, path, None, window, cx)
        })
    });
    cx.run_until_parked();
    stage.until_says(cx, "key-status", "нужен пароль");
    assert!(!stage.shows(cx, "key-text"));
    stage.type_in(cx, "new-key-password", "wrong");
    stage.until_says(cx, "key-status", "Пароль не подошёл");
    stage.opened.replace_text(cx, "new-key-password", WORD);
    stage.until_says(cx, "key-status", "Ed25519, пароль подошёл");
    stage.click(cx, "key-add");
    wait(&stage.opened, cx, "the dialog to close", |_, cx| {
        stage.form_gone(cx)
    });
    // No comment: named after the file.
    let key = stage.kept().remove(0);
    assert_eq!(key.name, "id_work");
    assert_eq!(
        stage.store.kept(&key.id, Secret::Passphrase).as_deref(),
        Some(WORD)
    );
}

#[gpui_kit::test]
fn a_password_that_cannot_be_saved_leaves_the_key(cx: &mut TestAppContext) {
    let stage = stage_in(cx, hosts(), FakeStore::new(Mood::Refuses));
    stage.page(cx);
    stage.dialog(cx, Source::Paste);
    stage.type_in(cx, "key-text", &key_text("work", Some(WORD)));
    stage.type_in(cx, "new-key-password", WORD);
    stage.until_says(cx, "key-status", "пароль подошёл");
    stage.click(cx, "key-add");
    wait(&stage.opened, cx, "the dialog to close", |_, cx| {
        stage.form_gone(cx)
    });
    assert_eq!(stage.kept().len(), 1);
    // And it is said.
    let told = stage.opened.in_window(cx, |window, cx| {
        use gpui_kit::component::WindowExt as _;
        window.notifications(cx).len()
    });
    assert_eq!(told, 1);
}

#[gpui_kit::test]
fn a_new_key_shows_its_public_half(cx: &mut TestAppContext) {
    let stage = stage(cx, hosts());
    stage.page(cx);

    // Closed before the key is kept: nothing stays.
    stage.dialog(cx, Source::Create);
    stage.type_in(cx, "new-key-name", "Брошенный");
    stage.opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("key-create", cx);
        window.render_frame(cx);
        window.click("key-cancel", cx);
    });
    cx.run_until_parked();
    assert!(stage.form_gone(cx));

    stage.dialog(cx, Source::Create);
    assert!(stage.label(cx, "key-kind-about").unwrap().contains("почти"));
    stage.type_in(cx, "new-key-name", "Новый");
    stage.click(cx, "key-create");
    stage.until(cx, "created-install");
    let kept = stage.kept();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!((&*kept[0].name, kept[0].locked), ("Новый", false));
    assert_eq!(
        stage.label(cx, "new-public-key").as_deref(),
        Some(&*kept[0].public_line())
    );
}

#[gpui_kit::test]
fn the_host_card_chooses_the_key(cx: &mut TestAppContext) {
    let store = FakeStore::new(Mood::Answers).with("web", Secret::Passphrase, "of the host");
    let stage = stage_in(cx, hosts(), store);
    cx.simulate_window_resize(stage.opened.window.into(), size(px(1180.), px(900.)));
    let key = stage.add("Work", Some(WORD));
    stage.page(cx);
    stage.click(cx, "nav-hosts");
    stage.click(cx, "host-web");
    let choice = |cx: &mut TestAppContext| stage.label(cx, "host-key-choice").unwrap();
    assert_eq!(choice(cx), "Ключ: Ключи из ~/.ssh");
    assert!(!stage.shows(cx, "host-key"));

    stage.choose(cx, "host-key-choice", 1);
    assert_eq!(choice(cx), "Ключ: Work");
    assert_eq!(stage.host(cx, "web").key_id.as_ref(), Some(&key.id));
    assert!(stage.shows(cx, "key-shared"));
    // What is typed here is the key's password, and it must open it.
    stage.until(cx, "host-passphrase");
    stage.type_in(cx, "host-passphrase", WORD);
    stage
        .opened
        .in_window(cx, |window, cx| window.press("enter", cx));
    stage.until(cx, "passphrase-saved");
    assert_eq!(
        stage.store.kept(&key.id, Secret::Passphrase).as_deref(),
        Some(WORD)
    );

    // The key, the separator is skipped: ~/.ssh, then a file.
    stage.choose(cx, "host-key-choice", 3);
    assert_eq!(choice(cx), "Ключ: Файл на диске");
    assert!(stage.shows(cx, "host-key"));
    stage.opened.replace_text(cx, "host-key", "/keys/id_web");
    assert_eq!(stage.host(cx, "web").key_path, "/keys/id_web");
    stage.choose(cx, "host-key-choice", 2);
    let web = stage.host(cx, "web");
    assert_eq!((web.key_id, &*web.key_path), (None, ""));
    assert!(!stage.shows(cx, "host-key"));
    // Choosing deletes no password of the host.
    assert_eq!(
        stage.store.kept("web", Secret::Passphrase).as_deref(),
        Some("of the host")
    );
}

/// A locked key that the host «web» signs in with, and both pages seen once.
fn shared_password(cx: &mut TestAppContext) -> (Stage, KeptKey) {
    let stage = stage(cx, hosts());
    cx.simulate_window_resize(stage.opened.window.into(), size(px(1180.), px(900.)));
    let key = stage.add("Work", Some(WORD));
    let id = key.id.clone();
    let app = stage.opened.app.clone();
    stage.opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.use_key("web", &id, window, cx))
    });
    stage.page(cx);
    stage.until(cx, "key-password-ask");
    stage.click(cx, "nav-hosts");
    stage.click(cx, "host-web");
    stage.until(cx, "host-passphrase");
    (stage, key)
}

#[gpui_kit::test]
fn the_keys_page_learns_what_the_host_card_changed(cx: &mut TestAppContext) {
    let (stage, key) = shared_password(cx);
    stage.type_in(cx, "host-passphrase", WORD);
    stage.click(cx, "save-passphrase");
    stage.until(cx, "passphrase-saved");
    stage.click(cx, "nav-keys");
    stage.until(cx, "key-password-saved");

    stage.click(cx, "nav-hosts");
    stage.click(cx, "delete-passphrase");
    stage.until(cx, "host-passphrase");
    stage.click(cx, "nav-keys");
    stage.until(cx, "key-password-ask");

    // Saved where neither card could see it: showing the page reads it.
    stage.click(cx, "nav-hosts");
    stage.saved_elsewhere(&key.id);
    stage.click(cx, "nav-keys");
    stage.until(cx, "key-password-saved");

    // A password being typed here outlasts a visit to the other page.
    stage.click(cx, "key-password-replace");
    stage.type_in(cx, "key-password", WORD);
    stage.click(cx, "nav-hosts");
    stage.click(cx, "nav-keys");
    stage.click(cx, "key-password-save");
    wait(&stage.opened, cx, "the typed password", |_, _| {
        stage.store.kept(&key.id, Secret::Passphrase).as_deref() == Some(WORD)
    });
}

#[gpui_kit::test]
fn the_host_card_learns_what_the_keys_page_changed(cx: &mut TestAppContext) {
    let (stage, key) = shared_password(cx);
    stage.click(cx, "nav-keys");
    stage.click(cx, "key-password-set");
    stage.type_in(cx, "key-password", WORD);
    stage.click(cx, "key-password-save");
    stage.until(cx, "key-password-saved");
    stage.click(cx, "nav-hosts");
    stage.until(cx, "passphrase-saved");

    stage.click(cx, "nav-keys");
    stage.click(cx, "key-password-delete");
    stage.until(cx, "key-password-ask");
    stage.click(cx, "nav-hosts");
    stage.until(cx, "host-passphrase");

    stage.type_in(cx, "host-passphrase", WORD);
    stage.click(cx, "nav-keys");
    stage.saved_elsewhere(&key.id);
    stage.click(cx, "nav-hosts");
    // The box stays with what was typed, and offers to keep the saved one.
    stage.until(cx, "keep-passphrase");
    stage.click(cx, "save-passphrase");
    wait(&stage.opened, cx, "the typed password", |_, _| {
        stage.store.kept(&key.id, Secret::Passphrase).as_deref() == Some(WORD)
    });
}

/// Installing runs a real script: it needs a POSIX shell.
#[gpui_kit::test]
fn a_key_is_installed_and_then_signs_in(cx: &mut TestAppContext) {
    if local_sh().is_none() {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    let server = TestServer::start(ServerOptions {
        sh_home: Some(home.path().to_path_buf()),
        ..ServerOptions::default()
    });
    let mut inner = server_host("srv", "Сервер", &server);
    inner.environment = Environment::Production;
    let stage = stage(cx, vec![inner]);
    let key = stage.add("Work", Some(WORD));
    stage.page(cx);

    stage.click(cx, "install-key");
    stage.click(cx, "install-on-srv");
    // A production server is confirmed first; cancelling starts nothing.
    stage.click(cx, "cancel");
    assert!(stage.opened.read(cx, |app| app.tabs.is_empty()));
    stage.click(cx, "install-key");
    stage.click(cx, "install-on-srv");
    stage.click(cx, "ok");

    // Through the usual screen: the host key, then the password of the host.
    wait(&stage.opened, cx, "the connection", |opened, cx| {
        opened.read(cx, |app| app.tabs.len() == 1)
    });
    stage.until(cx, "trust-key");
    stage.click(cx, "trust-key");
    type_password(&stage.opened, cx, 0);
    // The password of the key is not saved: it is asked for.
    stage.until(cx, "install-password");
    stage.type_in(cx, "install-password", "wrong");
    stage.click(cx, "install-continue");
    stage.until(cx, "install-continue");
    stage.type_in(cx, "install-password", WORD);
    stage.click(cx, "install-continue");
    stage.until(cx, "install-checked");
    assert_eq!(
        stage.label(cx, "install-written").as_deref(),
        Some("Открытый ключ записан на сервер")
    );
    assert_eq!(
        stage.label(cx, "install-checked").as_deref(),
        Some("Вход по этому ключу проверен")
    );
    let written = std::fs::read_to_string(home.path().join(".ssh/authorized_keys")).unwrap();
    assert!(written.contains(&key.public_line()), "{written}");
    // Nothing changes on the host until the person says so.
    assert_eq!(stage.host(cx, "srv").auth, AuthMethod::Password);
    stage.click(cx, "use-key");
    let host = stage.host(cx, "srv");
    assert_eq!((host.auth, host.key_id), (AuthMethod::Key, Some(key.id)));
    assert!(stage.shows(cx, "install-used"));
    assert!(!stage.shows(cx, "use-key"));
    stage.click(cx, "install-close");

    // The next connection signs in with the key.
    let app = stage.opened.app.clone();
    stage.opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            let tab = app.tabs[0].clone();
            app.remove_tab(&tab, window, cx);
        })
    });
    wait(&stage.opened, cx, "the connection to close", |_, _| {
        boxfish_core::ssh::active_for(&host_without_key(&server)).is_none()
    });
    let at = connect(&stage.opened, cx, "srv");
    wait(
        &stage.opened,
        cx,
        "the question for the key",
        |opened, cx| {
            crate::session_tests::see(opened, cx, at, |tab| tab.ask.is_some() || tab.is_live())
        },
    );
    stage.opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.input(WORD, cx);
        window.press("enter", cx);
    });
    wait_live(&stage.opened, cx, at);

    // A live connection is reused, and the key is found to be there.
    stage.opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            app.show_tab(None, window, cx);
            app.show_view(View::Keys, window, cx);
        })
    });
    cx.run_until_parked();
    stage.click(cx, "install-key");
    stage.click(cx, "install-on-srv");
    stage.click(cx, "ok");
    stage.until(cx, "install-password");
    stage.type_in(cx, "install-password", WORD);
    stage.click(cx, "install-continue");
    stage.until(cx, "install-checked");
    assert_eq!(
        stage.label(cx, "install-written").as_deref(),
        Some("Открытый ключ на сервере уже был")
    );
    assert_eq!(stage.opened.read(cx, |app| app.tabs.len()), 1);
}

fn host_without_key(server: &TestServer) -> Host {
    server_host("srv", "Сервер", server)
}

#[gpui_kit::test]
fn a_key_added_from_the_host_card_is_the_hosts(cx: &mut TestAppContext) {
    let stage = stage(cx, hosts());
    let app = stage.opened.app.clone();
    stage.opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            keys_dialogs::add_key(app, Source::Paste, Some("db".into()), window, cx)
        })
    });
    cx.run_until_parked();
    stage.type_in(cx, "key-text", &key_text("deploy", None));
    stage.until_says(cx, "key-status", "Ed25519");
    stage.click(cx, "key-add");
    wait(&stage.opened, cx, "the dialog to close", |_, cx| {
        stage.form_gone(cx)
    });
    let host = stage.host(cx, "db");
    assert_eq!(host.key_id, Some(stage.kept()[0].id.clone()));
    assert_eq!(host.auth, AuthMethod::Key);
    assert_eq!(stage.host(cx, "web").key_id, None);
}
