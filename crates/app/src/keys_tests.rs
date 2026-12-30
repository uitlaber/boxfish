//! UI tests of key files with a password: the question on the connect screen,
//! the field on the host card and the Windows Credential Manager behind both.
//!
//! The entries they make belong to hosts with a new id each and are removed
//! when a test ends, however it ends.

use crate::{
    session::{Ask, Phase},
    session_tests::{
        common::{ServerOptions, TestServer},
        connect, see, server_host, tab, wait, wait_live,
    },
    tests::{Opened, open},
};
use boxfish_core::{
    model::{AuthMethod, Host, new_id},
    secrets::{Secret, Store as _, System, Wanted},
    ssh::SecretKind,
};
use gpui_kit::{SharedString, TestAppContext, px, size, test::TestWindowExt as _};
use russh::keys::{Algorithm, PrivateKey, PublicKey, ssh_key::LineEnding};
use std::{
    path::PathBuf,
    sync::{Mutex, MutexGuard, PoisonError},
};

const PASS: &str = "open sesame";

/// The Credential Manager can lose a write while other threads use it, even for
/// other entries, so these tests take turns and no other test touches it.
static STORE: Mutex<()> = Mutex::new(());

/// Removes what a test left in the Credential Manager.
struct Entries(String, #[allow(dead_code)] MutexGuard<'static, ()>);

impl Drop for Entries {
    fn drop(&mut self) {
        for secret in [Secret::Password, Secret::Passphrase] {
            let _ = System.delete(&self.0, secret);
        }
    }
}

impl Entries {
    fn passphrase(&self) -> Option<String> {
        System
            .get(&self.0, Secret::Passphrase, &Wanted::default())
            .unwrap()
    }
}

struct Setup {
    opened: Opened,
    entries: Entries,
    /// Where the key and the server live as long as the test.
    _dir: tempfile::TempDir,
    _server: TestServer,
}

/// A window with one host that logs in with the key file `file`.
fn setup(cx: &mut TestAppContext, file: &str, public: PublicKey) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("id_locked");
    std::fs::write(&path, file).unwrap();
    let server = TestServer::start(ServerOptions {
        authorized: vec![public],
        ..ServerOptions::default()
    });
    let id = format!("test-{}", new_id());
    let mut host: Host = server_host(&id, "Ключник", &server);
    host.auth = AuthMethod::Key;
    host.key_path = path.display().to_string();
    let entries = Entries(id, STORE.lock().unwrap_or_else(PoisonError::into_inner));
    let opened = open(cx, vec![host]);
    // Tall enough for the whole card: the buttons of the password are clicked.
    cx.simulate_window_resize(opened.window.into(), size(px(1180.), px(900.)));
    cx.run_until_parked();
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            app.connect_env.secrets = Some(std::sync::Arc::new(System));
            app.refresh_secrets(window, cx);
        })
    });
    wait(&opened, cx, "what is saved", settled);
    Setup {
        opened,
        entries,
        _dir: dir,
        _server: server,
    }
}

/// A new OpenSSH key, encrypted with `PASS`.
fn openssh() -> (String, PublicKey) {
    let mut rng = russh::keys::key::safe_rng();
    let key = PrivateKey::random(&mut rng, Algorithm::Ed25519).unwrap();
    let locked = key.encrypt(&mut rng, PASS).unwrap();
    let file = locked.to_openssh(LineEnding::LF).unwrap().to_string();
    (file, key.public_key().clone())
}

/// A key file of another format, see `fixtures/README.md`.
fn fixture(name: &str) -> (String, PublicKey) {
    let folder = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/fixtures");
    let file = std::fs::read_to_string(folder.join(name)).unwrap();
    let public = std::fs::read_to_string(folder.join(format!("{name}.pub"))).unwrap();
    (file, PublicKey::from_openssh(&public).unwrap())
}

/// The card knows what is saved.
fn settled(opened: &Opened, cx: &mut TestAppContext) -> bool {
    !shown(opened, cx, "secret-busy")
}

fn click(opened: &Opened, cx: &mut TestAppContext, id: &str) {
    let id = SharedString::from(id.to_string());
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    });
    cx.run_until_parked();
    wait(opened, cx, "the store", settled);
}

fn shown(opened: &Opened, cx: &mut TestAppContext, id: &'static str) -> bool {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.try_find(id).is_some()
    })
}

fn asked(opened: &Opened, cx: &mut TestAppContext, at: usize) -> Option<bool> {
    see(opened, cx, at, |tab| match &tab.ask {
        Some(Ask::Secret(prompt)) => {
            assert!(matches!(prompt.kind, SecretKind::Passphrase { .. }));
            Some(prompt.retry)
        }
        _ => None,
    })
}

/// Connects, trusting a new server, up to the shell or a question about the
/// key. `None` is a shell without a question.
fn connect_up_to_the_key(setup: &Setup, cx: &mut TestAppContext) -> (usize, Option<bool>) {
    let opened = &setup.opened;
    let at = connect(opened, cx, &setup.entries.0);
    wait(opened, cx, "a question or the shell", |opened, cx| {
        see(opened, cx, at, |tab| tab.ask.is_some() || tab.is_live())
    });
    if see(opened, cx, at, |tab| {
        matches!(tab.ask, Some(Ask::HostKey(_)))
    }) {
        click(opened, cx, "trust-key");
        wait(opened, cx, "the key question or the shell", |opened, cx| {
            asked(opened, cx, at).is_some() || see(opened, cx, at, |tab| tab.is_live())
        });
    }
    (at, asked(opened, cx, at))
}

fn answer(setup: &Setup, cx: &mut TestAppContext, password: &str, remember: bool) {
    if remember {
        click(&setup.opened, cx, "remember");
    }
    setup.opened.replace_text(cx, "secret", password);
    click(&setup.opened, cx, "send-secret");
}

fn close_tab(setup: &Setup, cx: &mut TestAppContext) {
    click(&setup.opened, cx, "tab-close-0");
    click(&setup.opened, cx, "ok");
    wait(&setup.opened, cx, "the tab to close", |opened, cx| {
        opened.read(cx, |app| app.tabs.is_empty())
    });
}

/// Nothing written to the data folder holds the password.
fn assert_not_on_disk(setup: &Setup, cx: &mut TestAppContext) {
    let hosts = setup.opened.saved(cx, "hosts.json");
    assert!(hosts.contains(&setup.entries.0));
    for file in std::fs::read_dir(setup.opened.dir.path()).unwrap() {
        let path = file.unwrap().path();
        if let Ok(text) = std::fs::read_to_string(&path) {
            assert!(!text.contains(PASS), "{path:?}");
        }
    }
}

#[gpui_kit::test]
fn the_password_of_a_key_is_asked_and_remembered(cx: &mut TestAppContext) {
    let (file, public) = openssh();
    let setup = setup(cx, &file, public);
    let opened = &setup.opened;

    let (at, question) = connect_up_to_the_key(&setup, cx);
    assert_eq!(question, Some(false));
    assert!(!shown(opened, cx, "secret-wrong"));

    answer(&setup, cx, "guess", false);
    wait(opened, cx, "the second question", |opened, cx| {
        asked(opened, cx, at) == Some(true)
    });
    assert!(shown(opened, cx, "secret-wrong"));
    assert_eq!(setup.entries.passphrase(), None);

    answer(&setup, cx, PASS, true);
    wait_live(opened, cx, at);
    // It is saved on another thread, after the shell is there.
    wait(opened, cx, "the store", |_, _| {
        setup.entries.passphrase().as_deref() == Some(PASS)
    });
    let log = tab(opened, cx, at).read_with(cx, |tab, _| format!("{:?}", tab.log));
    assert!(!log.contains(PASS), "{log}");

    // The card of the host says it is saved.
    close_tab(&setup, cx);
    assert!(shown(opened, cx, "passphrase-saved"));
    assert_not_on_disk(&setup, cx);

    // The second connection asks nothing.
    let (at, question) = connect_up_to_the_key(&setup, cx);
    assert_eq!(question, None);
    wait_live(opened, cx, at);
}

#[gpui_kit::test]
fn the_card_saves_replaces_and_deletes_the_password_of_a_key(cx: &mut TestAppContext) {
    let (file, public) = openssh();
    let setup = setup(cx, &file, public);
    let opened = &setup.opened;
    assert!(shown(opened, cx, "host-passphrase"));
    assert!(!shown(opened, cx, "passphrase-saved"));

    opened.replace_text(cx, "host-passphrase", "a first try");
    click(opened, cx, "save-passphrase");
    assert!(shown(opened, cx, "passphrase-saved"));
    assert_eq!(setup.entries.passphrase().as_deref(), Some("a first try"));

    // Replacing can be given up, then done with Enter.
    click(opened, cx, "replace-passphrase");
    click(opened, cx, "keep-passphrase");
    assert_eq!(setup.entries.passphrase().as_deref(), Some("a first try"));
    click(opened, cx, "replace-passphrase");
    opened.in_window(cx, |window, cx| {
        window.input(PASS, cx);
        window.press("enter", cx);
    });
    cx.run_until_parked();
    wait(opened, cx, "the store", settled);
    assert_eq!(setup.entries.passphrase().as_deref(), Some(PASS));
    assert_not_on_disk(&setup, cx);

    // What the card saved is used without a question.
    let (at, question) = connect_up_to_the_key(&setup, cx);
    assert_eq!(question, None);
    wait_live(opened, cx, at);
    close_tab(&setup, cx);

    click(opened, cx, "delete-passphrase");
    assert_eq!(setup.entries.passphrase(), None);
    assert!(shown(opened, cx, "host-passphrase"));
    let (_, question) = connect_up_to_the_key(&setup, cx);
    assert_eq!(question, Some(false));
}

#[gpui_kit::test]
fn a_saved_password_that_no_longer_fits_is_asked_again(cx: &mut TestAppContext) {
    let (file, public) = openssh();
    let setup = setup(cx, &file, public);
    System
        .set(&setup.entries.0, Secret::Passphrase, "of the old key")
        .unwrap();

    // Asked at once, saying that what was tried did not fit.
    let (at, question) = connect_up_to_the_key(&setup, cx);
    assert_eq!(question, Some(true));
    assert!(shown(&setup.opened, cx, "secret-wrong"));

    answer(&setup, cx, PASS, true);
    wait_live(&setup.opened, cx, at);
    // It is saved on another thread, after the shell is there.
    wait(&setup.opened, cx, "the store", |_, _| {
        setup.entries.passphrase().as_deref() == Some(PASS)
    });
}

#[gpui_kit::test]
fn the_password_of_the_server_can_be_deleted_too(cx: &mut TestAppContext) {
    let (file, public) = openssh();
    let setup = setup(cx, &file, public);
    let opened = &setup.opened;
    let app = opened.app.clone();
    opened.in_window(cx, |_, cx| {
        app.update(cx, |app, cx| {
            let store = app.store.as_mut().unwrap();
            store.host_mut(&setup.entries.0).unwrap().auth = AuthMethod::Password;
            app.hosts_edited(cx);
        })
    });
    opened.replace_text(cx, "host-password", PASS);
    click(opened, cx, "save-password");
    assert!(shown(opened, cx, "password-saved"));
    click(opened, cx, "delete-password");
    assert!(shown(opened, cx, "host-password"));
    assert_eq!(
        System
            .get(&setup.entries.0, Secret::Password, &Wanted::default())
            .unwrap(),
        None
    );
}

/// PEM (PKCS#1 and PKCS#8) and both versions of PuTTY's PPK.
#[gpui_kit::test]
fn pem_and_ppk_keys_with_a_password_work(cx: &mut TestAppContext) {
    for name in ["pem_rsa", "pkcs8_ec", "ppk_v2", "ppk_v3"] {
        let (file, public) = fixture(name);
        let setup = setup(cx, &file, public);
        let (at, question) = connect_up_to_the_key(&setup, cx);
        assert_eq!(question, Some(false), "{name}");
        answer(&setup, cx, "guess", false);
        wait(&setup.opened, cx, "the second question", |opened, cx| {
            asked(opened, cx, at) == Some(true)
        });
        answer(&setup, cx, PASS, true);
        wait_live(&setup.opened, cx, at);
        // It is saved on another thread, after the shell is there.
        wait(&setup.opened, cx, name, |_, _| {
            setup.entries.passphrase().as_deref() == Some(PASS)
        });
    }
}

#[gpui_kit::test]
fn a_format_that_is_not_read_says_what_to_do(cx: &mut TestAppContext) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/fixtures/pem_camellia");
    let file = std::fs::read_to_string(path).unwrap();
    let setup = setup(cx, &file, openssh().1);
    let at = connect(&setup.opened, cx, &setup.entries.0);
    wait(&setup.opened, cx, "the host key question", |opened, cx| {
        see(opened, cx, at, |tab| tab.ask.is_some())
    });
    click(&setup.opened, cx, "trust-key");
    wait(&setup.opened, cx, "the failure", |opened, cx| {
        opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window.try_find("failure").is_some()
        })
    });
    let error = see(&setup.opened, cx, at, |tab| match &tab.phase {
        Phase::Failed(error) => error.to_string(),
        _ => String::new(),
    });
    assert!(error.contains("формат не поддерживается"), "{error}");
}
