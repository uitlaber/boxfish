//! The SSH core against a server running inside this process.

mod common;

use boxfish_core::model::{AuthMethod, Host, OsInfo};
use boxfish_core::secrets::Secret;
use boxfish_core::ssh::{self, Saved, known_hosts};
use boxfish_core::ssh::{
    ConnectEvent, ConnectOptions, Connected, Connecting, ContainerId, ContainerState, DockerAction,
    DockerError, Events, ExecOptions, FileKind, FollowEvent, ForwardSpec, HostKeyKind,
    HostKeyPrompt, PtySize, RecvError, SecretKind, SecretPrompt, SecretText, Session, SessionEvent,
    Shell, ShellEvent, SshError, Stage, TransferEvent, active, active_for, connect,
};
use common::docker::Mode;
use common::store::{FakeStore, Mood};
use common::{CODE, HOME, Interactive, ServerOptions, TestServer, USER, new_key, pattern};
use russh::MethodKind;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, EcdsaCurve, PrivateKey};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const PASSWORD: &str = "correct horse";
const WAIT: Duration = Duration::from_secs(20);

struct Env {
    dir: tempfile::TempDir,
    server: TestServer,
}

impl Env {
    fn new(options: ServerOptions) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("ssh")).unwrap();
        Self {
            dir,
            server: TestServer::start(options),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn known_hosts(&self) -> PathBuf {
        self.path("known_hosts")
    }

    fn host(&self) -> Host {
        let mut host = Host::new("test", "127.0.0.1");
        host.port = self.server.port;
        host.user = USER.into();
        host.auth = AuthMethod::Password;
        host
    }

    /// Options that keep away from the real `~/.ssh` and the SSH agent.
    fn options(&self) -> ConnectOptions {
        ConnectOptions {
            password: Some(PASSWORD.into()),
            known_hosts: Some(self.known_hosts()),
            ssh_dir: Some(self.path("ssh")),
            use_agent: false,
            detect_os: false,
            timeout: Duration::from_secs(10),
            ..ConnectOptions::default()
        }
    }

    /// Records the server's key as already trusted.
    fn trust(&self) {
        let key = self.server.state.options.host_keys[0].public_key();
        known_hosts::learn(&self.known_hosts(), "127.0.0.1", self.server.port, key).unwrap();
    }

    fn login(&self) -> Connected {
        self.login_with(self.options())
    }

    fn login_with(&self, options: ConnectOptions) -> Connected {
        self.trust();
        drive(connect(&self.host(), options), Script::default())
            .0
            .unwrap()
    }
}

/// Answers to give to the questions asked while connecting.
#[derive(Default)]
struct Script {
    trust: Option<bool>,
    secrets: VecDeque<Option<&'static str>>,
    answers: VecDeque<Option<Vec<String>>>,
}

#[derive(Default)]
struct Seen {
    stages: Vec<Stage>,
    log: Vec<String>,
    host_keys: Vec<HostKeyPrompt>,
    secrets: Vec<SecretPrompt>,
    prompts: Vec<String>,
    /// What was said about the store of secrets.
    store: Vec<bool>,
}

fn drive(mut connecting: Connecting, mut script: Script) -> (Result<Connected, SshError>, Seen) {
    let mut seen = Seen::default();
    loop {
        match connecting
            .events
            .recv_timeout(WAIT)
            .expect("connecting stalled")
        {
            ConnectEvent::Stage(stage) => seen.stages.push(stage),
            ConnectEvent::Log(line) => seen.log.push(line.text),
            ConnectEvent::StoreAsks(asks) => seen.store.push(asks),
            ConnectEvent::HostKey(prompt) => {
                seen.host_keys.push(prompt);
                connecting
                    .control
                    .trust_host_key(script.trust.expect("unexpected host key question"));
            }
            ConnectEvent::Secret(prompt) => {
                seen.secrets.push(prompt);
                let secret = script
                    .secrets
                    .pop_front()
                    .expect("unexpected secret question");
                connecting.control.send_secret(secret.map(SecretText::from));
            }
            ConnectEvent::Prompt(prompt) => {
                seen.prompts
                    .extend(prompt.prompts.into_iter().map(|line| line.text));
                let answer = script
                    .answers
                    .pop_front()
                    .expect("unexpected server question");
                connecting.control.answer_prompt(answer);
            }
            ConnectEvent::Connected(connected) => return (Ok(*connected), seen),
            ConnectEvent::Failed(error) => return (Err(error), seen),
        }
    }
}

fn write_key(path: &Path, key: &PrivateKey, passphrase: Option<&str>) {
    let key = match passphrase {
        Some(passphrase) => key
            .encrypt(&mut russh::keys::key::safe_rng(), passphrase)
            .unwrap(),
        None => key.clone(),
    };
    std::fs::write(path, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
}

/// Collects shell output until it contains `needle`.
fn read_until(events: &mut Events<ShellEvent>, needle: &str) -> String {
    let mut text = String::new();
    while !text.contains(needle) {
        match events.recv_timeout(WAIT).expect("shell stalled") {
            ShellEvent::Output(bytes) => text.push_str(&String::from_utf8_lossy(&bytes)),
            other => panic!("shell ended early: {other:?}, after {text:?}"),
        }
    }
    text
}

#[test]
fn password_login_asks_about_a_new_server_once() {
    let env = Env::new(ServerOptions::default());
    let script = Script {
        trust: Some(true),
        ..Script::default()
    };
    let (connected, seen) = drive(connect(&env.host(), env.options()), script);
    let session = connected.unwrap().session;
    assert!(session.is_alive());

    assert_eq!(seen.stages, [Stage::Network, Stage::HostKey, Stage::Auth]);
    let prompt = &seen.host_keys[0];
    assert_eq!(prompt.kind, HostKeyKind::New);
    assert_eq!(prompt.algorithm, "ssh-ed25519");
    assert!(
        prompt.fingerprint.starts_with("SHA256:"),
        "{}",
        prompt.fingerprint
    );
    let recorded = std::fs::read_to_string(env.known_hosts()).unwrap();
    assert!(
        recorded.contains(&format!("[127.0.0.1]:{} ssh-ed25519 ", env.server.port)),
        "{recorded}"
    );

    // Neither the log nor Debug output may reveal the password.
    let log = seen.log.join("\n");
    assert!(log.contains("Способы входа: password, publickey"), "{log}");
    assert!(!log.contains(PASSWORD), "{log}");
    assert!(!format!("{:?}", env.options()).contains(PASSWORD));

    // The second time the key is known and nothing is asked.
    let (again, seen) = drive(connect(&env.host(), env.options()), Script::default());
    again.unwrap();
    assert!(seen.host_keys.is_empty());
    assert_eq!(
        std::fs::read_to_string(env.known_hosts()).unwrap(),
        recorded
    );
}

#[test]
fn wrong_password_is_reported_and_can_be_retyped() {
    let env = Env::new(ServerOptions::default());
    env.trust();

    let saved = ConnectOptions {
        password: Some("wrong one".into()),
        ..env.options()
    };
    let (result, seen) = drive(connect(&env.host(), saved), Script::default());
    let error = result.unwrap_err();
    assert_eq!(error, SshError::WrongPassword);
    assert_eq!(error.to_string(), "Неверный пароль");
    assert!(!seen.log.join("\n").contains("wrong one"));

    // Without a saved password the user is asked, and asked again after a miss.
    let asked = ConnectOptions {
        password: None,
        ..env.options()
    };
    let script = Script {
        secrets: [Some("nope"), Some(PASSWORD)].into(),
        ..Script::default()
    };
    let (result, seen) = drive(connect(&env.host(), asked.clone()), script);
    result.unwrap();
    let password = |retry| SecretPrompt {
        kind: SecretKind::Password,
        retry,
        jump: None,
    };
    assert_eq!(seen.secrets, [password(false), password(true)]);

    // Declining to type a password cancels.
    let script = Script {
        secrets: [None].into(),
        ..Script::default()
    };
    let (result, _) = drive(connect(&env.host(), asked), script);
    assert_eq!(result.unwrap_err(), SshError::Cancelled);
}

/// Options that know no password, only a store.
fn with_store(env: &Env, store: &Arc<FakeStore>, patience: Option<Duration>) -> ConnectOptions {
    ConnectOptions {
        password: None,
        saved: Some(Saved {
            store: store.clone(),
            skip: None,
            patience,
        }),
        ..env.options()
    }
}

#[test]
fn a_store_is_asked_only_for_what_signing_in_needs() {
    let key = new_key(Algorithm::Ed25519);
    let env = Env::new(ServerOptions {
        authorized: vec![key.public_key().clone()],
        ..ServerOptions::default()
    });
    env.trust();
    let mut host = env.host();
    host.auth = AuthMethod::Key;
    let (plain, locked) = (env.path("plain_key"), env.path("locked_key"));
    write_key(&plain, &key, None);
    write_key(&locked, &key, Some("open sesame"));

    // It would never answer, and nobody notices.
    let silent = FakeStore::new(Mood::Silent);
    host.key_path = plain.display().to_string();
    let options = with_store(&env, &silent, None);
    let (result, seen) = drive(connect(&host, options), Script::default());
    result.unwrap();
    assert!(seen.store.is_empty());
    assert!(silent.calls().is_empty());

    let passphrase = format!("get {}/Passphrase", host.id);
    let store = FakeStore::new(Mood::Answers).with(&host.id, Secret::Passphrase, "open sesame");
    host.key_path = locked.display().to_string();
    let options = with_store(&env, &store, None);
    let (result, seen) = drive(connect(&host, options.clone()), Script::default());
    result.unwrap();
    assert!(seen.secrets.is_empty() && seen.store.is_empty());
    assert_eq!(store.calls(), std::slice::from_ref(&passphrase));

    // A default key of the folder is found out to be locked on the way.
    std::fs::create_dir_all(env.path("ssh")).unwrap();
    std::fs::rename(&locked, env.path("ssh").join("id_ed25519")).unwrap();
    host.key_path.clear();
    let (result, seen) = drive(connect(&host, options), Script::default());
    result.unwrap();
    assert!(seen.secrets.is_empty());
    assert_eq!(store.calls(), [passphrase.clone(), passphrase]);

    // One that did not fit is not taken again.
    let mut host = env.host();
    host.auth = AuthMethod::Password;
    let store = FakeStore::new(Mood::Answers).with(&host.id, Secret::Password, "wrong");
    let mut options = with_store(&env, &store, None);
    let (result, _) = drive(connect(&host, options.clone()), Script::default());
    assert_eq!(result.unwrap_err(), SshError::WrongPassword);
    options.saved.as_mut().unwrap().skip = Some(host.id.clone());
    let script = Script {
        secrets: [Some(PASSWORD)].into(),
        ..Script::default()
    };
    drive(connect(&host, options), script).0.unwrap();
    assert_eq!(store.calls().len(), 1);
}

#[test]
fn a_silent_store_holds_an_agent_for_a_while_and_a_person_as_long_as_they_like() {
    let env = Env::new(ServerOptions::default());
    env.trust();
    let accepted = || env.server.state.accepted.load(Ordering::SeqCst);
    let host = env.host();
    let store = FakeStore::new(Mood::Silent).with(&host.id, Secret::Password, PASSWORD);

    let started = Instant::now();
    let patient = with_store(&env, &store, Some(Duration::from_secs(2)));
    let (result, seen) = drive(connect(&host, patient), Script::default());
    let error = result.unwrap_err();
    assert_eq!(error, SshError::StoreSilent(2));
    assert!(error.is_of_store() && !error.may_pass());
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(seen.store, [true], "it never answered");
    // The answer that comes later signs nobody in.
    store.turn(Mood::Answers);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(accepted(), 0);

    // A person at the window waits, and the server is not kept waiting.
    store.turn(Mood::Silent);
    let answering = std::thread::spawn({
        let store = store.clone();
        move || {
            std::thread::sleep(Duration::from_millis(1700));
            store.turn(Mood::Answers);
        }
    });
    let options = with_store(&env, &store, None);
    let (result, seen) = drive(connect(&host, options), Script::default());
    result.unwrap();
    answering.join().unwrap();
    assert_eq!(seen.store, [true, false]);
    assert!(seen.secrets.is_empty());
    assert_eq!(accepted(), 1);
}

#[test]
fn a_refusal_ends_an_agents_way_and_asks_a_person_for_the_password() {
    let env = Env::new(ServerOptions::default());
    env.trust();
    let mut host = env.host();
    let store = FakeStore::new(Mood::Refuses).with(&host.id, Secret::Password, PASSWORD);
    let agents = with_store(&env, &store, Some(WAIT));
    let (result, seen) = drive(connect(&host, agents.clone()), Script::default());
    assert_eq!(result.unwrap_err(), SshError::StoreRefused);
    assert!(seen.secrets.is_empty() && seen.store.is_empty());
    assert_eq!(env.server.state.accepted.load(Ordering::SeqCst), 0);

    let script = Script {
        secrets: [Some(PASSWORD)].into(),
        ..Script::default()
    };
    let (result, seen) = drive(connect(&host, with_store(&env, &store, None)), script);
    result.unwrap();
    assert_eq!(seen.secrets.len(), 1);
    assert!(!seen.secrets[0].retry);
    assert_eq!(store.calls().len(), 2, "once for each connection");

    // The same on the way to another host.
    let mut far = env.host();
    host.id = "store-gate".into();
    far.via = Some(host.id.clone());
    let options = ConnectOptions {
        via: vec![ssh::Jump {
            host,
            password: None,
            passphrase: None,
        }],
        ..agents
    };
    let error = drive(connect(&far, options), Script::default())
        .0
        .unwrap_err();
    assert!(matches!(&error, SshError::Jump { id, .. } if id == "store-gate"));
    assert!(error.is_of_store());
}

#[test]
fn key_login_with_file_passphrase_and_default_keys() {
    let key = new_key(Algorithm::Ed25519);
    let stranger = new_key(Algorithm::Ed25519);
    let env = Env::new(ServerOptions {
        authorized: vec![key.public_key().clone()],
        ..ServerOptions::default()
    });
    env.trust();
    let options = ConnectOptions {
        password: None,
        ..env.options()
    };
    let host_with = |path: &Path| {
        let mut host = env.host();
        host.auth = AuthMethod::Key;
        host.key_path = path.display().to_string();
        host
    };

    // A plain key file.
    let plain = env.path("plain_key");
    write_key(&plain, &key, None);
    let (result, seen) = drive(
        connect(&host_with(&plain), options.clone()),
        Script::default(),
    );
    result.unwrap();
    assert_eq!(seen.stages, [Stage::Network, Stage::HostKey, Stage::Auth]);

    // An encrypted key: the passphrase is asked for, and asked again after a miss.
    let locked = env.path("locked_key");
    write_key(&locked, &key, Some("open sesame"));
    let script = Script {
        secrets: [Some("guess"), Some("open sesame")].into(),
        ..Script::default()
    };
    let (result, seen) = drive(connect(&host_with(&locked), options.clone()), script);
    result.unwrap();
    let passphrase = |retry| SecretPrompt {
        kind: SecretKind::Passphrase {
            key_id: None,
            key_path: locked.display().to_string(),
        },
        retry,
        jump: None,
    };
    assert_eq!(seen.secrets, [passphrase(false), passphrase(true)]);
    assert!(!seen.log.join("\n").contains("open sesame"));

    // A saved passphrase is used without asking.
    let saved = ConnectOptions {
        passphrase: Some("open sesame".into()),
        ..options.clone()
    };
    drive(connect(&host_with(&locked), saved), Script::default())
        .0
        .unwrap();

    // Declining the passphrase names the reason.
    let script = Script {
        secrets: [None].into(),
        ..Script::default()
    };
    let (result, _) = drive(connect(&host_with(&locked), options.clone()), script);
    let error = result.unwrap_err();
    assert_eq!(error, SshError::KeyEncrypted(locked.display().to_string()));
    assert!(error.to_string().contains("зашифрован"), "{error}");

    // A key the server does not know.
    let other = env.path("other_key");
    write_key(&other, &stranger, None);
    let (result, _) = drive(
        connect(&host_with(&other), options.clone()),
        Script::default(),
    );
    let error = result.unwrap_err();
    assert_eq!(error, SshError::KeyRejected);
    assert!(error.to_string().contains("Ключ не подошёл"), "{error}");

    // A missing key file.
    let (result, _) = drive(
        connect(&host_with(&env.path("absent")), options.clone()),
        Script::default(),
    );
    assert!(matches!(result.unwrap_err(), SshError::KeyNotFound(_)));

    // No path: the default keys of the given folder are tried, none at first.
    let mut host = env.host();
    host.auth = AuthMethod::Key;
    let (result, _) = drive(connect(&host, options.clone()), Script::default());
    assert_eq!(result.unwrap_err(), SshError::NoKeys);
    write_key(&env.path("ssh").join("id_ed25519"), &key, None);
    drive(connect(&host, options), Script::default()).0.unwrap();
}

#[test]
fn changed_server_key_is_refused_without_a_question() {
    let env = Env::new(ServerOptions::default());
    let impostor = new_key(Algorithm::Ed25519);
    known_hosts::learn(
        &env.known_hosts(),
        "127.0.0.1",
        env.server.port,
        impostor.public_key(),
    )
    .unwrap();
    let before = std::fs::read_to_string(env.known_hosts()).unwrap();

    // The script has no answer for a host key question: asking would panic.
    let (result, seen) = drive(connect(&env.host(), env.options()), Script::default());
    let error = result.unwrap_err();
    let SshError::HostKeyChanged {
        line, fingerprint, ..
    } = &error
    else {
        panic!("unexpected error: {error:?}");
    };
    assert_eq!(*line, 1);
    assert!(fingerprint.starts_with("SHA256:"));
    assert!(
        error
            .to_string()
            .contains("ключ сервера 127.0.0.1 изменился"),
        "{error}"
    );
    assert!(seen.host_keys.is_empty());
    assert_eq!(seen.stages, [Stage::Network, Stage::HostKey]);
    assert_eq!(std::fs::read_to_string(env.known_hosts()).unwrap(), before);
}

#[test]
fn key_of_another_algorithm_is_not_shown_as_a_new_server() {
    let env = Env::new(ServerOptions::default());
    let ecdsa = new_key(Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP256,
    });
    known_hosts::learn(
        &env.known_hosts(),
        "127.0.0.1",
        env.server.port,
        ecdsa.public_key(),
    )
    .unwrap();
    let before = std::fs::read_to_string(env.known_hosts()).unwrap();

    let script = Script {
        trust: Some(false),
        ..Script::default()
    };
    let (result, seen) = drive(connect(&env.host(), env.options()), script);
    assert_eq!(result.unwrap_err(), SshError::HostKeyRejected);
    let known = vec!["ecdsa-sha2-nistp256".to_string()];
    assert_eq!(
        seen.host_keys[0].kind,
        HostKeyKind::OtherAlgorithm { known }
    );
    assert_eq!(std::fs::read_to_string(env.known_hosts()).unwrap(), before);

    // After consent the new key is recorded next to the old one.
    let script = Script {
        trust: Some(true),
        ..Script::default()
    };
    drive(connect(&env.host(), env.options()), script)
        .0
        .unwrap();
    let after = std::fs::read_to_string(env.known_hosts()).unwrap();
    assert!(
        after.starts_with(&before) && after.contains("ssh-ed25519"),
        "{after}"
    );
}

#[test]
fn recorded_key_type_is_asked_for_first() {
    // The server has two keys; only its ECDSA one is recorded. The client
    // must ask for that type instead of being offered the unknown Ed25519.
    let ecdsa = new_key(Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP256,
    });
    let env = Env::new(ServerOptions {
        host_keys: vec![new_key(Algorithm::Ed25519), ecdsa.clone()],
        ..ServerOptions::default()
    });
    known_hosts::learn(
        &env.known_hosts(),
        "127.0.0.1",
        env.server.port,
        ecdsa.public_key(),
    )
    .unwrap();
    let (result, seen) = drive(connect(&env.host(), env.options()), Script::default());
    result.unwrap();
    assert!(seen.host_keys.is_empty());
}

#[test]
fn connecting_can_be_cancelled_and_times_out() {
    // While the user is looking at the host key question.
    let env = Env::new(ServerOptions::default());
    let mut connecting = connect(&env.host(), env.options());
    loop {
        match connecting.events.recv_timeout(WAIT).unwrap() {
            ConnectEvent::HostKey(_) => connecting.control.cancel(),
            ConnectEvent::Failed(error) => {
                assert_eq!(error, SshError::Cancelled);
                break;
            }
            ConnectEvent::Connected(_) => panic!("connected despite cancel"),
            _ => {}
        }
    }
    assert!(!env.known_hosts().exists());

    // A server that accepts the connection and then says nothing.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut host = env.host();
    host.port = silent.local_addr().unwrap().port();

    let mut connecting = connect(&host, env.options());
    std::thread::sleep(Duration::from_millis(300));
    let started = Instant::now();
    connecting.control.cancel();
    let cancelled = loop {
        if let ConnectEvent::Failed(error) = connecting.events.recv_timeout(WAIT).unwrap() {
            break error;
        }
    };
    assert_eq!(cancelled, SshError::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(2));

    let options = ConnectOptions {
        timeout: Duration::from_secs(1),
        ..env.options()
    };
    let started = Instant::now();
    let (result, _) = drive(connect(&host, options), Script::default());
    assert_eq!(result.unwrap_err(), SshError::Timeout(1));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn network_and_input_errors_are_named() {
    let env = Env::new(ServerOptions::default());

    // A port nobody listens on.
    let free = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut host = env.host();
    host.port = free;
    let (result, _) = drive(connect(&host, env.options()), Script::default());
    let error = result.unwrap_err();
    assert_eq!(
        error,
        SshError::ConnectionRefused(format!("127.0.0.1:{free}"))
    );
    assert!(error.to_string().contains("отклонил соединение"), "{error}");

    let mut host = env.host();
    host.address = "  ".into();
    let (result, _) = drive(connect(&host, env.options()), Script::default());
    assert_eq!(result.unwrap_err(), SshError::NoAddress);

    let mut host = env.host();
    host.user.clear();
    let (result, _) = drive(connect(&host, env.options()), Script::default());
    assert_eq!(result.unwrap_err(), SshError::NoUser);

    // A server that takes keys only, for a host set to log in by password.
    let keys_only = Env::new(ServerOptions {
        methods: vec![MethodKind::PublicKey],
        ..ServerOptions::default()
    });
    keys_only.trust();
    let (result, _) = drive(
        connect(&keys_only.host(), keys_only.options()),
        Script::default(),
    );
    assert_eq!(
        result.unwrap_err(),
        SshError::PasswordNotAllowed("publickey".into())
    );
}

#[test]
fn keyboard_interactive_password_and_second_factor() {
    // A lone hidden question is answered with the saved password.
    let env = Env::new(ServerOptions {
        interactive: Interactive::Password,
        methods: vec![MethodKind::KeyboardInteractive],
        ..ServerOptions::default()
    });
    env.trust();
    let (result, seen) = drive(connect(&env.host(), env.options()), Script::default());
    result.unwrap();
    assert!(seen.prompts.is_empty() && seen.secrets.is_empty());

    let wrong = ConnectOptions {
        password: Some("wrong".into()),
        ..env.options()
    };
    let (result, _) = drive(connect(&env.host(), wrong), Script::default());
    assert_eq!(result.unwrap_err(), SshError::WrongPassword);

    // The code question that follows goes to the user.
    let env = Env::new(ServerOptions {
        interactive: Interactive::PasswordThenCode,
        methods: vec![MethodKind::KeyboardInteractive],
        ..ServerOptions::default()
    });
    env.trust();
    let script = Script {
        answers: [Some(vec![CODE.to_string()])].into(),
        ..Script::default()
    };
    let (result, seen) = drive(connect(&env.host(), env.options()), script);
    result.unwrap();
    assert_eq!(seen.prompts, ["Verification code: "]);
    assert!(!seen.log.join("\n").contains(CODE));

    let script = Script {
        answers: [Some(vec!["000000".to_string()])].into(),
        ..Script::default()
    };
    let (result, _) = drive(connect(&env.host(), env.options()), script);
    assert_eq!(result.unwrap_err(), SshError::AuthFailed);

    let script = Script {
        answers: [None].into(),
        ..Script::default()
    };
    let (result, _) = drive(connect(&env.host(), env.options()), script);
    assert_eq!(result.unwrap_err(), SshError::Cancelled);
}

#[test]
fn shell_reports_size_resize_and_exit_code() {
    let env = Env::new(ServerOptions::default());
    env.trust();
    let options = ConnectOptions {
        shell: Some(PtySize {
            cols: 100,
            rows: 30,
        }),
        ..env.options()
    };
    let (connected, seen) = drive(connect(&env.host(), options), Script::default());
    assert_eq!(
        seen.stages,
        [Stage::Network, Stage::HostKey, Stage::Auth, Stage::Terminal]
    );
    let mut shell = connected.unwrap().shell.expect("a shell was asked for");

    read_until(&mut shell.events, "ready\n");
    assert!(shell.handle.write("size\n"));
    assert!(read_until(&mut shell.events, "\n").contains("size 100x30"));
    shell.handle.resize(PtySize {
        cols: 132,
        rows: 43,
    });
    shell.handle.write("size\n");
    assert!(read_until(&mut shell.events, "\n").contains("size 132x43"));
    shell.handle.write("привет\n");
    assert!(read_until(&mut shell.events, "\n").contains("привет"));

    shell.handle.write("exit 7\n");
    let exit = ShellEvent::Exit {
        code: Some(7),
        signal: None,
    };
    assert_eq!(shell.events.recv_timeout(WAIT).unwrap(), exit);
    assert_eq!(
        shell.events.recv_timeout(WAIT).unwrap(),
        ShellEvent::Closed(None)
    );
    assert!(shell.events.recv_timeout(WAIT).is_err());
}

#[test]
fn shell_output_waits_for_a_slow_reader() {
    const TOTAL: u64 = 24 * 1024 * 1024;
    let env = Env::new(ServerOptions::default());
    let session = env.login().session;
    let mut shell = session
        .open_shell(PtySize::default(), false)
        .wait()
        .unwrap();
    read_until(&mut shell.events, "ready\n");
    shell.handle.write(format!("flood {TOTAL}\n"));

    // Nobody reads: the server must stall instead of filling our memory.
    std::thread::sleep(Duration::from_millis(1500));
    let sent = env.server.state.flood_sent.load(Ordering::SeqCst);
    assert!(
        sent > 0 && sent < 8 * 1024 * 1024,
        "the server sent {sent} bytes to a reader that reads nothing"
    );

    // The shell still takes input while its output is stuck, and once read
    // every byte arrives in order.
    assert!(shell.handle.write("after\n"));
    let mut received = 0;
    while received < TOTAL {
        match shell.events.recv_timeout(WAIT).unwrap() {
            ShellEvent::Output(bytes) => {
                assert!(
                    bytes
                        .iter()
                        .enumerate()
                        .all(|(at, byte)| *byte == pattern(received + at as u64))
                );
                received += bytes.len() as u64;
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(received, TOTAL);
    read_until(&mut shell.events, "after\n");
}

#[test]
fn exec_separates_streams_and_respects_limits() {
    let env = Env::new(ServerOptions::default());
    let session = env.login().session;

    let output = session
        .exec("echo-both", ExecOptions::default())
        .wait()
        .unwrap();
    assert_eq!(
        (output.stdout_text().as_str(), output.stderr_text().as_str()),
        ("out", "err")
    );
    assert_eq!(output.exit_code, Some(3));
    assert!(!output.truncated && !output.success());

    let limited = ExecOptions {
        max_output: 1000,
        ..ExecOptions::default()
    };
    let output = session.exec("big 3000000", limited).wait().unwrap();
    assert!(output.truncated);
    assert_eq!(output.stdout.len(), 1000);
    assert!(
        output
            .stdout
            .iter()
            .enumerate()
            .all(|(at, byte)| *byte == pattern(at as u64))
    );

    let whole = ExecOptions {
        max_output: 4_000_000,
        ..ExecOptions::default()
    };
    let output = session.exec("big 3000000", whole).wait().unwrap();
    assert_eq!(
        (output.stdout.len(), output.exit_code, output.truncated),
        (3_000_000, Some(0), false)
    );

    let hurried = ExecOptions {
        timeout: Duration::from_millis(400),
        ..ExecOptions::default()
    };
    let started = Instant::now();
    let error = session.exec("sleep", hurried).wait().unwrap_err();
    assert_eq!(error, SshError::CommandTimeout(1));
    assert!(started.elapsed() < Duration::from_secs(5));

    // The connection survives all of that.
    let output = session
        .exec("echo-both", ExecOptions::default())
        .wait()
        .unwrap();
    assert_eq!(output.exit_code, Some(3));
}

#[test]
fn a_dropped_command_is_ended_only_when_asked_for() {
    let env = Env::new(ServerOptions::default());
    let session = env.login().session;
    let server = &env.server;
    let signals = || server.state.signals.lock().unwrap().clone();
    let begin = |end_when_dropped| {
        let begun = || server.state.execs.load(Ordering::SeqCst);
        let before = begun();
        let options = ExecOptions {
            end_when_dropped,
            ..ExecOptions::default()
        };
        let task = session.exec("sleep", options);
        eventually("the command begins", || begun() > before);
        task
    };
    let left = begin(false);
    let ended = begin(true);
    drop(left);
    drop(ended);
    eventually("the server is told", || !signals().is_empty());
    // The connection goes on, and only one of the two was told to end.
    let after = ExecOptions {
        end_when_dropped: true,
        ..ExecOptions::default()
    };
    let output = session.exec("echo-both", after).wait().unwrap();
    assert_eq!(output.exit_code, Some(3));
    assert_eq!(signals(), ["TERM"]);
}

#[test]
fn a_closing_connection_first_ends_its_commands() {
    let env = Env::new(ServerOptions::default());
    let state = &env.server.state;
    for round in 1..=20 {
        let session = env.login().session;
        let begun = state.execs.load(Ordering::SeqCst);
        let options = ExecOptions {
            end_when_dropped: true,
            ..ExecOptions::default()
        };
        let task = session.exec("sleep", options);
        eventually("the command begins", || {
            state.execs.load(Ordering::SeqCst) > begun
        });
        // The order of "stop all" at its worst: the connection goes first.
        session.disconnect();
        assert!(!session.is_alive());
        drop(task);
        eventually("the server is told", || {
            state.signals.lock().unwrap().len() == round
        });
    }
}

#[test]
fn system_is_recognised_and_failure_to_do_so_is_harmless() {
    let env = Env::new(ServerOptions::default());
    let session = env
        .login_with(ConnectOptions {
            detect_os: true,
            ..env.options()
        })
        .session;
    let ubuntu = OsInfo {
        id: "ubuntu".into(),
        name: "Ubuntu 24.04 LTS".into(),
    };
    let mut events = session.subscribe();
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SessionEvent::Os(ubuntu.clone())
    );
    assert_eq!(session.os(), Some(ubuntu.clone()));
    // A late subscriber is told what is already known.
    assert_eq!(
        session.subscribe().recv_timeout(WAIT).unwrap(),
        SessionEvent::Os(ubuntu)
    );

    let env = Env::new(ServerOptions {
        os_release: "garbage".into(),
        ..ServerOptions::default()
    });
    let session = env
        .login_with(ConnectOptions {
            detect_os: true,
            ..env.options()
        })
        .session;
    assert_eq!(session.detect_os().wait().unwrap(), None);
    assert_eq!(session.os(), None);
    assert!(session.is_alive());
}

fn megabytes(count: usize) -> Vec<u8> {
    (0..count * 1024 * 1024)
        .map(|at| (at as u64).wrapping_mul(2654435761).to_le_bytes()[3])
        .collect()
}

fn sftp_round_trip(posix_rename: bool) {
    let env = Env::new(ServerOptions {
        posix_rename,
        ..ServerOptions::default()
    });
    let session = env.login().session;
    let sftp = session.sftp().wait().unwrap();
    assert_eq!(sftp.home().wait().unwrap(), HOME);

    let dir = format!("{HOME}/work");
    sftp.create_dir(dir.as_str()).wait().unwrap();

    // Up and down again, several megabytes.
    let data = megabytes(5);
    let local = env.path("upload.bin");
    std::fs::write(&local, &data).unwrap();
    let remote = format!("{dir}/data.bin");
    let mut upload = sftp.upload(&local, remote.as_str());
    let mut last = 0;
    let sent = loop {
        match upload.events.recv_timeout(WAIT).unwrap() {
            TransferEvent::Progress { done, total } => {
                assert!(done >= last && total == data.len() as u64);
                last = done;
            }
            TransferEvent::Finished { bytes } => break bytes,
            TransferEvent::Failed(error) => panic!("upload failed: {error}"),
        }
    };
    assert_eq!(sent, data.len() as u64);
    assert!(last > 0, "no progress was reported");
    assert!(env.server.state.fs.lock().unwrap().file(&remote) == Some(data.as_slice()));

    let back = env.path("download.bin");
    assert_eq!(
        sftp.download(remote.as_str(), &back).wait().unwrap(),
        data.len() as u64
    );
    assert!(std::fs::read(&back).unwrap() == data);
    assert!(!env.path("download.bin.boxfish-part").exists());

    // Editing a file keeps its permissions.
    let note = format!("{dir}/note.txt");
    sftp.create_file(note.as_str()).wait().unwrap();
    assert!(sftp.create_file(note.as_str()).wait().is_err());
    env.server
        .state
        .fs
        .lock()
        .unwrap()
        .nodes
        .get_mut(&note)
        .unwrap()
        .mode = 0o600;
    sftp.write_file(note.as_str(), "первая версия".into())
        .wait()
        .unwrap();
    sftp.write_file(note.as_str(), "вторая".into())
        .wait()
        .unwrap();
    assert_eq!(
        sftp.read_file(note.as_str(), 1024).wait().unwrap(),
        "вторая".as_bytes()
    );
    assert_eq!(
        sftp.stat(note.as_str()).wait().unwrap().permissions,
        Some(0o600)
    );

    // The end of a file, then only what is added to it.
    let log = format!("{dir}/app.log");
    let put = |data: &[u8]| env.server.state.fs.lock().unwrap().add_file(&log, data);
    let tail = |from, most| {
        let part = sftp.read_tail(log.as_str(), from, most).wait().unwrap();
        (part.start, part.data, part.size)
    };
    put(b"0123456789");
    assert_eq!(tail(None, 4), (6, b"6789".to_vec(), 10));
    assert_eq!(tail(None, 100), (0, b"0123456789".to_vec(), 10));
    assert_eq!(tail(Some(10), 4), (10, Vec::new(), 10));
    put(b"0123456789abc");
    assert_eq!(tail(Some(10), 4), (10, b"abc".to_vec(), 13));
    // More was added than is read at once, and the file was started anew.
    assert_eq!(tail(Some(2), 4), (9, b"9abc".to_vec(), 13));
    put(b"new");
    assert_eq!(tail(Some(13), 100), (0, b"new".to_vec(), 3));
    let gone = sftp.read_tail(format!("{dir}/no.log"), None, 4).wait();
    assert!(matches!(gone, Err(SshError::NotFound(_))));
    assert!(sftp.read_tail(dir.as_str(), None, 4).wait().is_err());
    env.server.state.fs.lock().unwrap().nodes.remove(&log);

    let too_large = sftp.read_file(remote.as_str(), 1024).wait().unwrap_err();
    assert_eq!(
        too_large,
        SshError::TooLarge {
            size: data.len() as u64,
            limit: 1024
        }
    );

    // Writing through a symlink changes the file it points to and keeps the link.
    let link = format!("{dir}/link.txt");
    env.server
        .state
        .fs
        .lock()
        .unwrap()
        .add_link(&link, "note.txt");
    sftp.write_file(link.as_str(), "через ссылку".into())
        .wait()
        .unwrap();
    assert_eq!(
        sftp.read_file(note.as_str(), 1024).wait().unwrap(),
        "через ссылку".as_bytes()
    );
    assert_eq!(
        sftp.stat(link.as_str()).wait().unwrap().kind,
        FileKind::Symlink
    );
    assert_eq!(sftp.read_link(link.as_str()).wait().unwrap(), "note.txt");

    // Listing: folders first, then names; details are filled in.
    sftp.create_dir(format!("{dir}/zeta")).wait().unwrap();
    env.server
        .state
        .fs
        .lock()
        .unwrap()
        .add_link(&format!("{dir}/alpha"), "zeta");
    let listing = sftp.list(dir.as_str()).wait().unwrap();
    let names: Vec<&str> = listing.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, ["alpha", "zeta", "data.bin", "link.txt", "note.txt"]);
    let (alpha, big) = (&listing[0], &listing[2]);
    assert!(alpha.kind == FileKind::Symlink && alpha.target_is_dir && alpha.opens_as_dir());
    assert!(!listing[3].target_is_dir);
    assert_eq!(
        (big.kind, big.size, big.modified),
        (FileKind::File, data.len() as u64, Some(1_700_000_000))
    );
    assert_eq!(
        (big.path.as_str(), big.permissions_text().as_str()),
        (remote.as_str(), "rw-r--r--")
    );

    // Rename and remove.
    let renamed = format!("{dir}/renamed.txt");
    sftp.rename(note.as_str(), renamed.as_str()).wait().unwrap();
    assert!(
        sftp.rename(renamed.as_str(), remote.as_str())
            .wait()
            .is_err(),
        "rename must not overwrite"
    );
    sftp.remove_file(renamed.as_str()).wait().unwrap();
    assert_eq!(
        sftp.stat(renamed.as_str()).wait().unwrap_err(),
        SshError::NotFound(renamed.clone())
    );
    assert!(
        sftp.remove_dir(dir.as_str(), false).wait().is_err(),
        "the folder is not empty"
    );

    // No temporary files are left behind.
    let leftovers: Vec<String> = env.server.state.fs.lock().unwrap().paths();
    assert!(
        leftovers.iter().all(|path| !path.contains("boxfish")),
        "{leftovers:?}"
    );
}

#[test]
fn sftp_round_trip_with_atomic_rename() {
    sftp_round_trip(true);
}

#[test]
fn sftp_round_trip_on_a_plain_server() {
    sftp_round_trip(false);
}

#[test]
fn cancelled_download_leaves_no_file() {
    let env = Env::new(ServerOptions::default());
    let session = env.login().session;
    let sftp = session.sftp().wait().unwrap();
    let remote = format!("{HOME}/huge.bin");
    env.server
        .state
        .fs
        .lock()
        .unwrap()
        .add_file(&remote, &megabytes(24));

    let local = env.path("huge.bin");
    let mut download = sftp.download(remote.as_str(), &local);
    let outcome = loop {
        match download.events.recv_timeout(WAIT).unwrap() {
            TransferEvent::Progress { .. } => download.cancel(),
            last => break last,
        }
    };
    assert_eq!(outcome, TransferEvent::Failed(SshError::Cancelled));
    assert!(
        !local.exists(),
        "a cancelled download must not look finished"
    );
    assert!(!env.path("huge.bin.boxfish-part").exists());

    // A missing remote file is an error, and it leaves nothing either.
    let error = sftp
        .download(format!("{HOME}/absent"), &local)
        .wait()
        .unwrap_err();
    assert_eq!(error, SshError::NotFound(format!("{HOME}/absent")));
    assert!(!local.exists());
    assert!(session.is_alive());
}

#[test]
fn interrupted_write_keeps_the_old_contents() {
    let env = Env::new(ServerOptions::default());
    let session = env.login().session;
    let sftp = session.sftp().wait().unwrap();
    let path = format!("{HOME}/config.yml");
    env.server
        .state
        .fs
        .lock()
        .unwrap()
        .add_file(&path, b"old contents");

    // The line is cut after 200 KB of a 2 MB save.
    *env.server.state.write_budget.lock().unwrap() = Some(200 * 1024);
    let error = sftp
        .write_file(path.as_str(), megabytes(2))
        .wait()
        .unwrap_err();
    assert!(matches!(error, SshError::Disconnected(_)), "{error:?}");
    assert_eq!(
        env.server.state.fs.lock().unwrap().file(&path),
        Some(&b"old contents"[..])
    );

    // The same for an upload over an existing file.
    let env = Env::new(ServerOptions {
        posix_rename: false,
        ..ServerOptions::default()
    });
    let session = env.login().session;
    let sftp = session.sftp().wait().unwrap();
    env.server
        .state
        .fs
        .lock()
        .unwrap()
        .add_file(&path, b"old contents");
    let local = env.path("new.bin");
    std::fs::write(&local, megabytes(2)).unwrap();
    *env.server.state.write_budget.lock().unwrap() = Some(200 * 1024);
    assert!(sftp.upload(&local, path.as_str()).wait().is_err());
    assert_eq!(
        env.server.state.fs.lock().unwrap().file(&path),
        Some(&b"old contents"[..])
    );
}

fn recursive_delete(listing_follows_links: bool) {
    let env = Env::new(ServerOptions {
        listing_follows_links,
        ..ServerOptions::default()
    });
    let session = env.login().session;
    let sftp = session.sftp().wait().unwrap();
    {
        let mut fs = env.server.state.fs.lock().unwrap();
        fs.add_dir(&format!("{HOME}/keep"));
        fs.add_file(&format!("{HOME}/keep/precious.txt"), b"do not delete");
        fs.add_dir(&format!("{HOME}/proj"));
        fs.add_file(&format!("{HOME}/proj/a.txt"), b"a");
        fs.add_dir(&format!("{HOME}/proj/sub"));
        fs.add_dir(&format!("{HOME}/proj/sub/deep"));
        fs.add_file(&format!("{HOME}/proj/sub/deep/b.txt"), b"b");
        fs.add_link(&format!("{HOME}/proj/sub/outside"), &format!("{HOME}/keep"));
        fs.add_link(
            &format!("{HOME}/proj/file-link"),
            &format!("{HOME}/keep/precious.txt"),
        );
        fs.add_link(&format!("{HOME}/proj/dangling"), "/nowhere");
        fs.add_link(&format!("{HOME}/keep-link"), &format!("{HOME}/keep"));
    }

    sftp.remove_dir(format!("{HOME}/proj"), true)
        .wait()
        .unwrap();
    // A symlink given as the root is removed as a link.
    sftp.remove_dir(format!("{HOME}/keep-link"), true)
        .wait()
        .unwrap();

    let fs = env.server.state.fs.lock().unwrap();
    let left: Vec<String> = fs
        .paths()
        .into_iter()
        .filter(|path| path.starts_with(HOME))
        .collect();
    assert_eq!(
        left,
        [
            HOME.to_string(),
            format!("{HOME}/keep"),
            format!("{HOME}/keep/precious.txt")
        ]
    );
    assert_eq!(
        fs.file(&format!("{HOME}/keep/precious.txt")),
        Some(&b"do not delete"[..])
    );
}

#[test]
fn recursive_delete_does_not_follow_symlinks() {
    recursive_delete(false);
}

#[test]
fn recursive_delete_distrusts_a_listing_that_follows_links() {
    recursive_delete(true);
}

/// A TCP server that sends back whatever it receives.
fn echo_server() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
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

fn echo_through(port: u16, message: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut socket = std::net::TcpStream::connect(("127.0.0.1", port))?;
    socket.set_read_timeout(Some(WAIT))?;
    socket.write_all(message)?;
    let mut reply = vec![0; message.len()];
    socket.read_exact(&mut reply)?;
    Ok(reply)
}

#[test]
fn local_tunnel_starts_stops_and_reports_a_busy_port() {
    let env = Env::new(ServerOptions::default());
    let session = env.login().session;
    let spec = ForwardSpec {
        local_port: 0,
        remote_host: "127.0.0.1".into(),
        remote_port: echo_server(),
    };

    let tunnel = session.forward_local(spec.clone()).wait().unwrap();
    let port = tunnel.local_port();
    assert!(port != 0 && tunnel.is_running());
    let message = megabytes(1);
    assert!(echo_through(port, &message).unwrap() == message);
    assert_eq!(
        echo_through(port, b"second connection").unwrap(),
        b"second connection"
    );

    let busy = ForwardSpec {
        local_port: port,
        ..spec.clone()
    };
    let error = session.forward_local(busy.clone()).wait().err().unwrap();
    assert_eq!(error, SshError::PortInUse(port));
    assert!(error.to_string().contains("уже занят"), "{error}");

    tunnel.stop();
    let deadline = Instant::now() + Duration::from_secs(5);
    while tunnel.is_running() {
        assert!(Instant::now() < deadline, "the tunnel did not stop");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(echo_through(port, b"closed").is_err());
    // The port is free again.
    let again = session.forward_local(busy).wait().unwrap();
    assert_eq!(
        echo_through(again.local_port(), b"again").unwrap(),
        b"again"
    );

    // A target that refuses connections closes the local side, nothing more.
    let free = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let dead = ForwardSpec {
        remote_port: free,
        ..spec
    };
    let dead = session.forward_local(dead).wait().unwrap();
    assert!(echo_through(dead.local_port(), b"nobody home").is_err());
    assert!(session.is_alive());
}

#[test]
fn one_connection_serves_shell_exec_sftp_and_tunnels() {
    let env = Env::new(ServerOptions::default());
    let host = env.host();
    assert!(active(&host.id).is_none());
    env.trust();
    let options = ConnectOptions {
        shell: Some(PtySize::default()),
        ..env.options()
    };
    let Connected { session, shell } = drive(connect(&host, options), Script::default()).0.unwrap();
    let mut shell = shell.unwrap();

    read_until(&mut shell.events, "ready\n");
    let sftp = session.sftp().wait().unwrap();
    let tunnel = session
        .forward_local(ForwardSpec {
            local_port: 0,
            remote_host: "127.0.0.1".into(),
            remote_port: echo_server(),
        })
        .wait()
        .unwrap();
    // All at once, on the connection found through the registry.
    let found: Session = active(&host.id).expect("the connection is registered");

    // The connection remembers where it goes, however the host is edited later.
    assert_eq!(found.target(), host.target());
    assert!(found.matches(&host));
    let mut spaced = host.clone();
    spaced.address = format!(" {} ", host.address);
    assert!(found.matches(&spaced));
    for edit in [
        (|host: &mut Host| host.address = "127.0.0.2".into()) as fn(&mut Host),
        |host| host.port += 1,
        |host| host.user = "root".into(),
        |host| host.id = "another".into(),
    ] {
        let mut edited = host.clone();
        edit(&mut edited);
        assert!(!found.matches(&edited));
    }
    let running = found.exec(
        "big 2000000",
        ExecOptions {
            max_output: 4_000_000,
            ..ExecOptions::default()
        },
    );
    let listing = session.sftp().wait().unwrap().list(HOME);
    shell.handle.write("ping\n");
    assert_eq!(
        echo_through(tunnel.local_port(), b"tunnel").unwrap(),
        b"tunnel"
    );
    assert_eq!(running.wait().unwrap().stdout.len(), 2_000_000);
    assert!(listing.wait().unwrap().is_empty());
    assert_eq!(sftp.home().wait().unwrap(), HOME);
    read_until(&mut shell.events, "ping\n");

    assert_eq!(env.server.state.accepted.load(Ordering::SeqCst), 1);
}

#[test]
fn lost_connection_is_reported_everywhere() {
    let env = Env::new(ServerOptions::default());
    let host = env.host();
    env.trust();
    let options = ConnectOptions {
        shell: Some(PtySize::default()),
        ..env.options()
    };
    let Connected { session, shell } = drive(connect(&host, options), Script::default()).0.unwrap();
    let mut shell = shell.unwrap();
    read_until(&mut shell.events, "ready\n");
    let sftp = session.sftp().wait().unwrap();
    let tunnel = session
        .forward_local(ForwardSpec {
            local_port: 0,
            remote_host: "127.0.0.1".into(),
            remote_port: echo_server(),
        })
        .wait()
        .unwrap();
    let mut events = session.subscribe();

    env.server.state.kill_connections();

    let SessionEvent::Closed(Some(lost)) = events.recv_timeout(WAIT).unwrap() else {
        panic!("the session did not report the loss");
    };
    assert!(matches!(lost, SshError::Disconnected(_)), "{lost:?}");
    assert!(
        lost.to_string().starts_with("Соединение разорвано"),
        "{lost}"
    );
    assert_eq!(
        shell.events.recv_timeout(WAIT).unwrap(),
        ShellEvent::Closed(Some(lost.clone()))
    );
    assert!(!session.is_alive());
    assert!(active(&host.id).is_none());
    assert!(!shell.handle.write("too late\n") || shell.handle.is_closed() || !session.is_alive());

    assert_eq!(
        session
            .exec("echo-both", ExecOptions::default())
            .wait()
            .unwrap_err(),
        lost
    );
    assert_eq!(
        session.open_shell(PtySize::default(), false).wait().err(),
        Some(lost.clone())
    );
    assert!(matches!(
        sftp.list(HOME).wait().unwrap_err(),
        SshError::Disconnected(_)
    ));
    assert!(matches!(
        session.sftp().wait().err(),
        Some(SshError::Disconnected(_))
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    while tunnel.is_running() {
        assert!(
            Instant::now() < deadline,
            "the tunnel outlived its connection"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // A late subscriber learns it too.
    assert_eq!(
        session.subscribe().recv_timeout(WAIT).unwrap(),
        SessionEvent::Closed(Some(lost))
    );
}

#[test]
fn closing_from_this_side_is_not_an_error() {
    let env = Env::new(ServerOptions::default());
    let options = ConnectOptions {
        shell: Some(PtySize::default()),
        ..env.options()
    };
    let Connected { session, shell } = env.login_with(options);
    let mut shell = shell.unwrap();
    read_until(&mut shell.events, "ready\n");
    let mut events = session.subscribe();

    session.disconnect();
    assert_eq!(
        events.recv_timeout(WAIT).unwrap(),
        SessionEvent::Closed(None)
    );
    assert_eq!(
        shell.events.recv_timeout(WAIT).unwrap(),
        ShellEvent::Closed(None)
    );
    assert!(!session.is_alive());
    assert!(
        session
            .exec("echo-both", ExecOptions::default())
            .wait()
            .is_err()
    );
}

/// Reads what is left in a closed shell. The last event must be `Closed(None)`.
fn ends_quietly(events: &mut Events<ShellEvent>) {
    let mut last = None;
    loop {
        match events.recv_timeout(WAIT) {
            Ok(event) => last = Some(event),
            Err(RecvError::Closed) => break,
            Err(error) => panic!("the shell did not end: {error:?}, after {last:?}"),
        }
    }
    assert_eq!(last, Some(ShellEvent::Closed(None)));
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A connection held by its shell alone, as in a tab.
fn only_a_shell(env: &Env) -> (String, Shell) {
    let options = ConnectOptions {
        shell: Some(PtySize::default()),
        ..env.options()
    };
    let Connected { session, shell } = env.login_with(options);
    let mut shell = shell.unwrap();
    read_until(&mut shell.events, "ready\n");
    let id = session.host_id().to_string();
    drop(session);
    assert!(active(&id).is_some(), "the shell must hold the connection");
    (id, shell)
}

#[test]
fn closing_a_shell_ends_it_and_frees_the_connection() {
    let env = Env::new(ServerOptions::default());
    let (id, mut shell) = only_a_shell(&env);
    let other = shell.handle.clone();
    // What was written before closing still reaches the server.
    for at in 0..50 {
        shell.handle.write(format!("line {at}\n"));
    }
    shell.handle.close();

    assert!(other.is_closed() && !other.write("late\n"));
    ends_quietly(&mut shell.events);
    wait_until("the connection outlived its last shell", || {
        active(&id).is_none()
    });
    wait_until("the last input was lost", || {
        env.server.state.shell_lines.lock().unwrap().len() == 50
    });
}

#[test]
fn dropping_the_last_handle_closes_the_shell() {
    let env = Env::new(ServerOptions::default());
    let (id, shell) = only_a_shell(&env);
    let Shell { handle, mut events } = shell;
    let last = handle.clone();
    drop(handle);
    last.write("still here\n");
    read_until(&mut events, "still here\n");

    drop(last);
    ends_quietly(&mut events);
    wait_until("the connection outlived its last shell", || {
        active(&id).is_none()
    });
}

#[test]
fn closing_works_while_nobody_reads_the_output() {
    let env = Env::new(ServerOptions::default());
    for by_drop in [false, true] {
        let (id, shell) = only_a_shell(&env);
        let Shell { handle, mut events } = shell;
        let sent = || env.server.state.flood_sent.load(Ordering::SeqCst);
        env.server.state.flood_sent.store(0, Ordering::SeqCst);
        handle.write(format!("flood {}\n", 24 * 1024 * 1024));
        // Until the server stalls, so that our side waits for a reader too.
        let mut before = 0;
        wait_until("the server never stalled", || sent() > 0);
        loop {
            std::thread::sleep(Duration::from_millis(500));
            if sent() == before {
                break;
            }
            before = sent();
        }

        if !by_drop {
            handle.close();
        }
        drop(handle);
        // Nothing has been read yet, and the connection is already free.
        wait_until("an unread shell held the connection", || {
            active(&id).is_none()
        });
        ends_quietly(&mut events);
    }
}

#[test]
fn closing_a_shell_leaves_the_other_channels_alone() {
    let env = Env::new(ServerOptions::default());
    let session = env.login().session;
    let mut first = session
        .open_shell(PtySize::default(), false)
        .wait()
        .unwrap();
    let mut second = session
        .open_shell(PtySize::default(), false)
        .wait()
        .unwrap();
    read_until(&mut first.events, "ready\n");
    read_until(&mut second.events, "ready\n");
    let sftp = session.sftp().wait().unwrap();
    let tunnel = session
        .forward_local(ForwardSpec {
            local_port: 0,
            remote_host: "127.0.0.1".into(),
            remote_port: echo_server(),
        })
        .wait()
        .unwrap();
    let running = session.exec(
        "big 2000000",
        ExecOptions {
            max_output: 4_000_000,
            ..ExecOptions::default()
        },
    );

    // The closed shell is the worst kind: stuck in output nobody reads.
    first.handle.write(format!("flood {}\n", 24 * 1024 * 1024));
    std::thread::sleep(Duration::from_millis(500));
    first.handle.close();
    ends_quietly(&mut first.events);

    assert_eq!(running.wait().unwrap().stdout.len(), 2_000_000);
    second.handle.write("ping\n");
    read_until(&mut second.events, "ping\n");
    assert_eq!(sftp.home().wait().unwrap(), HOME);
    assert_eq!(
        echo_through(tunnel.local_port(), b"tunnel").unwrap(),
        b"tunnel"
    );
    let mut third = session
        .open_shell(PtySize::default(), false)
        .wait()
        .unwrap();
    read_until(&mut third.events, "ready\n");
    assert!(session.is_alive());
    assert_eq!(env.server.state.accepted.load(Ordering::SeqCst), 1);
}

#[test]
fn revoked_server_key_cannot_be_trusted() {
    let env = Env::new(ServerOptions::default());
    let key = env.server.state.options.host_keys[0]
        .public_key()
        .to_openssh()
        .unwrap();

    // Recorded as trusted and, further down, revoked: the revocation wins.
    env.trust();
    let mut text = std::fs::read_to_string(env.known_hosts()).unwrap();
    text.push_str(&format!("@revoked * {key}\n"));
    std::fs::write(env.known_hosts(), &text).unwrap();
    // The script has no answer for a host key question: asking would panic.
    let (result, seen) = drive(connect(&env.host(), env.options()), Script::default());
    let error = result.unwrap_err();
    let SshError::HostKeyRevoked { line, .. } = &error else {
        panic!("unexpected error: {error:?}");
    };
    assert_eq!(*line, 2);
    assert!(error.to_string().contains("отозван"), "{error}");
    assert!(seen.host_keys.is_empty());
    assert_eq!(seen.stages, [Stage::Network, Stage::HostKey]);

    // Revoked for some other host and never trusted here: not "a new server".
    std::fs::write(env.known_hosts(), format!("@revoked old.example {key}\n")).unwrap();
    let (result, seen) = drive(connect(&env.host(), env.options()), Script::default());
    assert!(matches!(
        result.unwrap_err(),
        SshError::HostKeyRevoked { line: 1, .. }
    ));
    assert!(seen.host_keys.is_empty());
    assert_eq!(
        std::fs::read_to_string(env.known_hosts()).unwrap(),
        format!("@revoked old.example {key}\n")
    );
}

#[test]
fn unreadable_known_hosts_stops_the_connection() {
    let env = Env::new(ServerOptions::default());
    // A folder where the file should be: it exists and cannot be read.
    let options = ConnectOptions {
        known_hosts: Some(env.path("ssh")),
        ..env.options()
    };
    let (result, seen) = drive(connect(&env.host(), options), Script::default());
    let error = result.unwrap_err();
    assert!(matches!(error, SshError::KnownHosts(_)), "{error:?}");
    assert!(
        seen.host_keys.is_empty(),
        "an unreadable file must not look like a new server"
    );
}

/// Waits until no temporary file of ours is left on the server.
fn assert_no_leftovers(env: &Env) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let leftovers: Vec<String> = env.server.state.fs.lock().unwrap().paths();
        if leftovers.iter().all(|path| !path.contains("boxfish")) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "temporary files were left: {leftovers:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn unsafe_overwrite_needs_an_explicit_choice() {
    let env = Env::new(ServerOptions::default());
    let session = env.login().session;
    let sftp = session.sftp().wait().unwrap();
    let contents = |path: &str| {
        env.server
            .state
            .fs
            .lock()
            .unwrap()
            .file(path)
            .map(<[u8]>::to_vec)
    };

    // A file of another owner, which a rename would silently hand over to us.
    let foreign = format!("{HOME}/foreign.conf");
    env.server
        .state
        .fs
        .lock()
        .unwrap()
        .add_file(&foreign, b"old");
    env.server
        .state
        .fs
        .lock()
        .unwrap()
        .nodes
        .get_mut(&foreign)
        .unwrap()
        .uid = 0;
    let error = sftp
        .write_file(foreign.as_str(), b"new".to_vec())
        .wait()
        .unwrap_err();
    assert_eq!(error, SshError::WouldOverwriteInPlace(foreign.clone()));
    assert!(
        error.to_string().contains("нельзя сохранить безопасно"),
        "{error}"
    );
    assert_eq!(contents(&foreign).unwrap(), b"old");
    assert_no_leftovers(&env);

    sftp.write_file_in_place(foreign.as_str(), b"new".to_vec())
        .wait()
        .unwrap();
    assert_eq!(contents(&foreign).unwrap(), b"new");
    assert_eq!(env.server.state.fs.lock().unwrap().nodes[&foreign].uid, 0);

    // A folder where files cannot be created, holding a writable file.
    let fixed = format!("{HOME}/fixed.conf");
    env.server.state.fs.lock().unwrap().add_file(&fixed, b"old");
    env.server.state.deny_create.store(true, Ordering::SeqCst);
    let error = sftp
        .write_file(fixed.as_str(), b"new".to_vec())
        .wait()
        .unwrap_err();
    assert_eq!(error, SshError::WouldOverwriteInPlace(fixed.clone()));
    assert_eq!(contents(&fixed).unwrap(), b"old");

    let local = env.path("fixed.conf");
    std::fs::write(&local, b"uploaded").unwrap();
    let error = sftp.upload(&local, fixed.as_str()).wait().unwrap_err();
    assert_eq!(error, SshError::WouldOverwriteInPlace(fixed.clone()));
    assert_eq!(contents(&fixed).unwrap(), b"old");
    assert_eq!(
        sftp.upload_in_place(&local, fixed.as_str()).wait().unwrap(),
        8
    );
    assert_eq!(contents(&fixed).unwrap(), b"uploaded");

    // A new file there is simply not allowed; nothing is there to overwrite.
    let absent = format!("{HOME}/absent.conf");
    let error = sftp
        .write_file(absent.as_str(), b"new".to_vec())
        .wait()
        .unwrap_err();
    assert_eq!(error, SshError::PermissionDenied(absent.clone()));
    assert!(contents(&absent).is_none());
}

/// Passes bytes between a client and the server until told to go silent.
/// Silent means the sockets stay open and nothing moves, like a dead route.
struct Proxy {
    port: u16,
    silent: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

fn pump(
    mut from: std::net::TcpStream,
    mut to: std::net::TcpStream,
    silent: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    from.set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    let mut buffer = [0; 16 * 1024];
    loop {
        if silent.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                if silent.load(Ordering::SeqCst) || to.write_all(&buffer[..read]).is_err() {
                    continue;
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => break,
        }
    }
    let _ = to.shutdown(std::net::Shutdown::Both);
}

impl Proxy {
    fn start(target: u16) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let silent = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = silent.clone();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let server = std::net::TcpStream::connect(("127.0.0.1", target)).unwrap();
                let (client_too, server_too) =
                    (client.try_clone().unwrap(), server.try_clone().unwrap());
                let (up, down) = (flag.clone(), flag.clone());
                std::thread::spawn(move || pump(client, server, up));
                std::thread::spawn(move || pump(server_too, client_too, down));
            }
        });
        Self { port, silent }
    }
}

#[test]
fn silent_server_is_noticed_by_keepalive() {
    let env = Env::new(ServerOptions::default());
    let proxy = Proxy::start(env.server.port);
    let mut host = env.host();
    host.port = proxy.port;
    let key = env.server.state.options.host_keys[0].public_key();
    known_hosts::learn(&env.known_hosts(), "127.0.0.1", proxy.port, key).unwrap();

    let options = ConnectOptions {
        keepalive: Some(Duration::from_millis(150)),
        ..env.options()
    };
    let session = drive(connect(&host, options), Script::default())
        .0
        .unwrap()
        .session;
    let mut events = session.subscribe();

    // An idle but answering server survives many keepalive rounds.
    std::thread::sleep(Duration::from_millis(1200));
    assert!(session.is_alive());
    assert!(events.try_recv().is_none());

    proxy.silent.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let event = events
        .recv_timeout(Duration::from_secs(10))
        .expect("silence was not noticed");
    let lost = SshError::Disconnected("сервер перестал отвечать".into());
    assert_eq!(event, SessionEvent::Closed(Some(lost.clone())));
    // Three unanswered keepalives, not a single missed one.
    assert!(
        started.elapsed() > Duration::from_millis(400),
        "{:?}",
        started.elapsed()
    );
    assert!(!session.is_alive());
    assert_eq!(
        session
            .exec("echo-both", ExecOptions::default())
            .wait()
            .unwrap_err(),
        lost
    );
}

/// A stand-in SSH agent on a named pipe of its own. The real agent is not touched.
#[cfg(windows)]
mod fake_agent {
    use russh::keys::PrivateKey;
    use russh::keys::agent::client::AgentClient;
    use tokio::net::windows::named_pipe::ServerOptions;

    pub struct FakeAgent {
        pub pipe: String,
        _runtime: tokio::runtime::Runtime,
    }

    pub fn start(keys: &[&PrivateKey]) -> FakeAgent {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let pipe = format!(
            r"\\.\pipe\boxfish-test-agent-{}-{number}",
            std::process::id()
        );
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let first = ServerOptions::new()
                .first_pipe_instance(true)
                .create(&pipe)
                .unwrap();
            let name = pipe.clone();
            let connections = futures::stream::unfold(first, move |server| {
                let name = name.clone();
                async move {
                    server.connect().await.ok()?;
                    let next = ServerOptions::new().create(&name).ok()?;
                    Some((Ok(server), next))
                }
            });
            tokio::spawn(russh::keys::agent::server::serve(Box::pin(connections), ()));
            let mut client = AgentClient::connect_named_pipe(&pipe).await.unwrap();
            for key in keys {
                client.add_identity(key, &[]).await.unwrap();
            }
        });
        FakeAgent {
            pipe,
            _runtime: runtime,
        }
    }
}

#[cfg(windows)]
#[test]
fn key_from_an_agent_on_a_given_pipe() {
    let key = new_key(Algorithm::Ed25519);
    let stranger = new_key(Algorithm::Ed25519);
    let env = Env::new(ServerOptions {
        authorized: vec![key.public_key().clone()],
        ..ServerOptions::default()
    });
    env.trust();
    let mut host = env.host();
    host.auth = AuthMethod::Key;
    let with_agent = |pipe: &str| ConnectOptions {
        password: None,
        use_agent: true,
        agent_path: Some(pipe.to_string()),
        ..env.options()
    };

    // The agent holds the right key and one the server rejects, in any order.
    let agent = fake_agent::start(&[&stranger, &key]);
    let (result, seen) = drive(connect(&host, with_agent(&agent.pipe)), Script::default());
    result.unwrap();
    let log = seen.log.join("\n");
    assert!(log.contains("Ключей в SSH-агенте: 2"), "{log}");
    assert!(log.contains("Пробую ключ из агента SHA256:"), "{log}");

    // An agent with only a wrong key.
    let agent = fake_agent::start(&[&stranger]);
    let (result, _) = drive(connect(&host, with_agent(&agent.pipe)), Script::default());
    assert_eq!(result.unwrap_err(), SshError::KeyRejected);

    // An empty agent, and no agent at all: there are simply no keys.
    let agent = fake_agent::start(&[]);
    let (result, _) = drive(connect(&host, with_agent(&agent.pipe)), Script::default());
    assert_eq!(result.unwrap_err(), SshError::NoKeys);
    let (result, _) = drive(
        connect(&host, with_agent(r"\\.\pipe\boxfish-test-no-such-agent")),
        Script::default(),
    );
    assert_eq!(result.unwrap_err(), SshError::NoKeys);

    // With a key file set for the host, the agent is not consulted.
    let agent = fake_agent::start(&[&key]);
    let file = env.path("stranger_key");
    write_key(&file, &stranger, None);
    host.key_path = file.display().to_string();
    let (result, seen) = drive(connect(&host, with_agent(&agent.pipe)), Script::default());
    assert_eq!(result.unwrap_err(), SshError::KeyRejected);
    assert!(!seen.log.join("\n").contains("агент"));
}

fn join(env: &Env, host: &Host) -> Session {
    drive(connect(host, env.options()), Script::default())
        .0
        .unwrap()
        .session
}

/// Tells two connections to one server apart: closing one of a pair of
/// clones is seen by the other.
fn is_same(found: Option<Session>, expected: &Session) -> bool {
    let mut events = expected.subscribe();
    let Some(found) = found else { return false };
    found.disconnect();
    events.recv_timeout(Duration::from_millis(500)) == Ok(SessionEvent::Closed(None))
}

#[test]
fn an_older_connection_is_found_when_the_newest_is_cut_or_closed() {
    let env = Env::new(ServerOptions::default());
    env.trust();
    let host = env.host();
    let first = join(&env, &host);
    let second = join(&env, &host);
    assert_eq!(env.server.state.accepted.load(Ordering::SeqCst), 2);

    // The newest is cut while someone still holds it.
    let mut events = second.subscribe();
    env.server.state.kill_last_connection();
    assert!(matches!(
        events.recv_timeout(WAIT).unwrap(),
        SessionEvent::Closed(Some(_))
    ));
    assert!(first.is_alive() && !second.is_alive());
    assert!(active(&host.id).is_some() && active_for(&host).is_some());

    // The newest is closed: by hand, then by letting go of it.
    let third = join(&env, &host);
    third.disconnect();
    assert!(!third.is_alive());
    assert!(active(&host.id).is_some() && active_for(&host).is_some());
    drop(join(&env, &host));
    assert!(active_for(&host).is_some());

    // While both live the newest goes first; the registry holds neither.
    let fifth = join(&env, &host);
    assert!(is_same(active(&host.id), &fifth));
    assert!(is_same(active(&host.id), &first));
    assert!(active(&host.id).is_none());
    let last = join(&env, &host);
    drop(last);
    wait_until("the registry held a connection", || {
        active(&host.id).is_none()
    });
}

#[test]
fn the_connection_that_fits_the_edited_host_is_found() {
    let old = Env::new(ServerOptions::default());
    let new = Env::new(ServerOptions::default());
    old.trust();
    new.trust();
    let host = old.host();
    let mut moved = new.host();
    moved.id = host.id.clone();
    let to_old = join(&old, &host);
    let to_new = join(&new, &moved);

    assert_eq!(active(&host.id).unwrap().target(), moved.target());
    assert_eq!(active_for(&moved).unwrap().target(), moved.target());
    // The host points back: the older connection is the right one.
    assert_eq!(active_for(&host).unwrap().target(), host.target());
    let mut elsewhere = host.clone();
    elsewhere.user = "root".into();
    assert!(active_for(&elsewhere).is_none());

    drop(to_old);
    wait_until("a closed connection was found", || {
        active_for(&host).is_none()
    });
    assert!(active_for(&moved).is_some());
    drop(to_new);
}

/// Library and server words are for the log; the error itself is in Russian.
#[test]
fn original_error_text_stays_in_the_log() {
    let original = "Исходный текст ошибки: ";
    let env = Env::new(ServerOptions::default());
    env.trust();

    // A server that is not SSH at all.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut host = env.host();
    host.port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut socket in listener.incoming().flatten() {
            let _ = socket.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
        }
    });
    let (result, seen) = drive(connect(&host, env.options()), Script::default());
    let shown = result.unwrap_err().to_string();
    let words = shown.replace("SSH", "");
    assert!(
        !words.contains(|c: char| c.is_ascii_alphabetic()),
        "{shown}"
    );
    assert_eq!(seen.log.last(), Some(&shown));
    assert!(
        seen.log.iter().any(|line| line.starts_with(original)),
        "{:?}",
        seen.log
    );

    // A file that is no key.
    let path = env.path("not-a-key");
    std::fs::write(&path, "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n").unwrap();
    let mut host = env.host();
    host.auth = AuthMethod::Key;
    host.key_path = path.display().to_string();
    let (result, seen) = drive(connect(&host, env.options()), Script::default());
    let Err(SshError::KeyUnreadable(_, reason)) = result else {
        panic!("{result:?}");
    };
    assert!(
        !reason.contains(|c: char| c.is_ascii_alphabetic()),
        "{reason}"
    );
    assert!(
        seen.log.iter().any(|line| line.starts_with(original)),
        "{:?}",
        seen.log
    );

    // On a live connection the originals go to whoever keeps its log.
    let session = env.login().session;
    let mut originals = session.originals();
    let sftp = session.sftp().wait().unwrap();
    sftp.create_dir(format!("{HOME}/full")).wait().unwrap();
    sftp.create_file(format!("{HOME}/full/file"))
        .wait()
        .unwrap();
    let error = sftp
        .remove_dir(format!("{HOME}/full"), false)
        .wait()
        .unwrap_err();
    assert_eq!(
        error,
        SshError::Sftp(format!("{HOME}/full: сервер не смог это выполнить"))
    );
    assert!(
        originals
            .recv_timeout(WAIT)
            .unwrap()
            .starts_with(&format!("{original}{HOME}/full: "))
    );
}

fn key_host(env: &Env, path: &Path) -> Host {
    let mut host = env.host();
    host.auth = AuthMethod::Key;
    host.key_path = path.display().to_string();
    host
}

#[test]
fn an_encrypted_pkcs8_key_is_asked_for_its_password() {
    let key = new_key(Algorithm::Ed25519);
    let env = Env::new(ServerOptions {
        authorized: vec![key.public_key().clone()],
        ..ServerOptions::default()
    });
    env.trust();
    let path = env.path("pkcs8_key");
    let mut file = Vec::new();
    russh::keys::encode_pkcs8_pem_encrypted(&key, b"open sesame", 16, &mut file).unwrap();
    std::fs::write(&path, file).unwrap();
    let options = ConnectOptions {
        password: None,
        ..env.options()
    };

    let script = Script {
        secrets: [Some("guess"), Some("open sesame")].into(),
        ..Script::default()
    };
    let (result, seen) = drive(connect(&key_host(&env, &path), options.clone()), script);
    result.unwrap();
    let retries: Vec<bool> = seen.secrets.iter().map(|prompt| prompt.retry).collect();
    assert_eq!(retries, [false, true]);

    let script = Script {
        secrets: [None].into(),
        ..Script::default()
    };
    let (result, _) = drive(connect(&key_host(&env, &path), options), script);
    let error = result.unwrap_err();
    assert_eq!(error, SshError::KeyEncrypted(path.display().to_string()));
    assert!(error.to_string().contains("пароль ключа"), "{error}");
}

#[test]
fn unsupported_pem_keys_say_how_to_save_them_again() {
    let env = Env::new(ServerOptions::default());
    env.trust();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    // A cipher of the old PEM form that nobody uses.
    for name in ["pem_rsa_camellia"] {
        // Neither asked for a password nor told that a saved one is wrong.
        for saved in [None, Some("open sesame")] {
            let options = ConnectOptions {
                password: None,
                passphrase: saved.map(SecretText::from),
                ..env.options()
            };
            let host = key_host(&env, &fixtures.join(name));
            let (result, seen) = drive(connect(&host, options), Script::default());
            let error = result.unwrap_err();
            assert!(seen.secrets.is_empty(), "{name}");
            assert!(
                matches!(error, SshError::KeyUnreadable(..)),
                "{name}: {error:?}"
            );
            let text = error.to_string();
            assert!(text.contains("формат не поддерживается"), "{text}");
            assert!(text.contains("ssh-keygen -p -f <копия ключа>"), "{text}");
            assert!(text.contains("переписывает файл"), "{text}");
        }
    }
}

#[test]
fn a_host_is_reached_through_another_one() {
    let (gate, inner) = (
        Env::new(ServerOptions::default()),
        Env::new(ServerOptions::default()),
    );
    let mut first = gate.host();
    first.id = "way-gate".into();
    first.name = "gateway".into();
    let mut far = inner.host();
    far.id = "way-far".into();
    far.via = Some(first.id.clone());
    let hosts = [far.clone(), first.clone()];
    let options = |password: Option<&str>| ConnectOptions {
        known_hosts: Some(gate.known_hosts()),
        via: ssh::route(&far, &hosts)
            .into_iter()
            .map(|host| ssh::Jump {
                host,
                password: password.map(Into::into),
                passphrase: None,
            })
            .collect(),
        ..inner.options()
    };

    // Without the way the host is not tried directly.
    let direct = ConnectOptions {
        via: Vec::new(),
        ..options(None)
    };
    let refused = drive(connect(&far, direct), Script::default()).0;
    assert_eq!(refused.err(), Some(SshError::NoJump));
    let accepted = |bench: &Env| bench.server.state.accepted.load(Ordering::SeqCst);
    assert_eq!((accepted(&gate), accepted(&inner)), (0, 0));

    // Both keys are asked about, and the password of the one on the way.
    let script = Script {
        trust: Some(true),
        secrets: [Some(PASSWORD)].into(),
        ..Script::default()
    };
    let (connected, seen) = drive(connect(&far, options(None)), script);
    let session = connected.unwrap().session;
    let names = |jump: &Option<ssh::JumpHost>| jump.as_ref().map(|jump| jump.name.clone());
    let asked: Vec<_> = seen.host_keys.iter().map(|key| names(&key.jump)).collect();
    assert_eq!(asked, [Some("gateway".to_string()), None]);
    assert_eq!(seen.secrets.len(), 1);
    assert_eq!(seen.secrets[0].jump.as_ref().unwrap().id, "way-gate");
    assert!(seen.log.iter().any(|line| line.starts_with("gateway: ")));
    assert!(session.matches(&far));
    let mut moved = far.clone();
    moved.via = None;
    assert!(!session.matches(&moved));
    let output = session.exec("echo hi", ssh::ExecOptions::default()).wait();
    assert!(output.is_ok());

    // The open connection of the one on the way is used again.
    let mut other = far.clone();
    other.id = "way-other".into();
    let (again, seen) = drive(connect(&other, options(None)), Script::default());
    assert!(seen.secrets.is_empty());
    assert_eq!(accepted(&gate), 1);
    drop(again.unwrap());

    // It lives as long as somebody goes through it.
    assert!(ssh::active("way-gate").is_some());
    drop(session);
    let gone = std::time::Instant::now();
    while ssh::active("way-gate").is_some() {
        assert!(gone.elapsed() < WAIT, "the way stays open");
        std::thread::sleep(Duration::from_millis(10));
    }

    // A failure says where it happened, and a wrong saved password is its own.
    let script = Script {
        secrets: [None].into(),
        ..Script::default()
    };
    let (failed, _) = drive(connect(&far, options(Some("wrong"))), script);
    match failed.err() {
        Some(SshError::Cancelled) => {}
        Some(SshError::Jump { id, .. }) => assert_eq!(id, "way-gate"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_way_that_is_broken_or_goes_round_is_no_way() {
    let host = |id: &str, via: Option<&str>| {
        let mut host = Host::new(id, "10.0.0.1");
        host.id = id.into();
        host.via = via.map(Into::into);
        host
    };
    let ids = |hosts: &[Host]| -> Vec<String> {
        let way = ssh::route(&hosts[0], hosts);
        way.into_iter().map(|host| host.id).collect()
    };
    let chain = [host("a", Some("b")), host("b", Some("c")), host("c", None)];
    assert_eq!(ids(&chain), ["c", "b"]);
    assert!(ids(&[host("a", None)]).is_empty());
    assert!(ids(&[host("a", Some("gone"))]).is_empty());
    assert!(ids(&[host("a", Some("b")), host("b", Some("a"))]).is_empty());
    assert!(ids(&[host("a", Some("b")), host("b", Some("b"))]).is_empty());
}

// ---- Docker ----

/// What a followed log gave until `needle` or its end.
fn follow_until(follow: &mut ssh::Follow, needle: &str) -> (String, Option<Option<u32>>) {
    let mut text = String::new();
    loop {
        if !needle.is_empty() && text.contains(needle) {
            return (text, None);
        }
        match follow.events.recv_timeout(WAIT).expect("the log stalled") {
            FollowEvent::Data(data) => text.push_str(&String::from_utf8_lossy(&data)),
            FollowEvent::End { code, .. } => return (text, Some(code)),
        }
    }
}

fn eventually(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < WAIT, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn containers_are_listed_and_managed() {
    let env = Env::new(ServerOptions::default());
    env.server.state.docker.lock().unwrap().demo();
    let session = env.login().session;

    let list = session.containers().wait().unwrap().unwrap();
    assert_eq!(list.len(), 5);
    let usage = session.container_usage().wait().unwrap().unwrap();
    assert_eq!(usage.len(), 3);
    let report = list.iter().find(|c| c.name == "old-report").unwrap();
    assert_eq!(report.state, ContainerState::Exited);

    session
        .container_action(DockerAction::Start, &report.id)
        .wait()
        .unwrap()
        .unwrap();
    let list = session.containers().wait().unwrap().unwrap();
    assert!(
        list.iter()
            .any(|c| c.name == "old-report" && c.state == ContainerState::Running)
    );
    env.server.state.docker.lock().unwrap().fail_action =
        Some("Error response from daemon: port is already allocated".into());
    let failed = session
        .container_action(DockerAction::Restart, &report.id)
        .wait()
        .unwrap();
    assert_eq!(
        failed,
        Err(DockerError::Failed(
            "Error response from daemon: port is already allocated".into()
        ))
    );

    for (mode, wanted) in [
        (Mode::Missing, DockerError::NotInstalled),
        (Mode::Denied, DockerError::Denied),
        (Mode::Down, DockerError::Down),
    ] {
        env.server.state.docker.lock().unwrap().mode = mode;
        assert_eq!(session.containers().wait().unwrap(), Err(wanted));
    }
}

#[test]
fn a_followed_log_ends_on_the_server_when_dropped() {
    let env = Env::new(ServerOptions::default());
    env.server.state.docker.lock().unwrap().demo();
    let session = env.login().session;
    let docker = &env.server.state.docker;
    let id = ContainerId::new(&docker.lock().unwrap().get("shop-web").id.clone()).unwrap();

    let mut follow = session.follow_container(&id, None).wait().unwrap();
    follow_until(&mut follow, "favicon");
    docker.lock().unwrap().say("shop-web", "one more");
    follow_until(&mut follow, "one more");
    assert_eq!(docker.lock().unwrap().followers, 1);
    drop(follow);
    eventually("docker logs was not ended", || {
        docker.lock().unwrap().followers == 0
    });

    // The container stops: the log ends by itself.
    let mut follow = session.follow_container(&id, None).wait().unwrap();
    follow_until(&mut follow, "one more");
    docker
        .lock()
        .unwrap()
        .set_state("shop-web", "exited", "Exited (0) 1 second ago");
    assert_eq!(follow_until(&mut follow, "").1, Some(Some(0)));

    docker
        .lock()
        .unwrap()
        .set_state("shop-web", "running", "Up 1 second");
    let mut follow = session.follow_container(&id, None).wait().unwrap();
    follow_until(&mut follow, "one more");
    env.server.state.kill_connections();
    loop {
        if let FollowEvent::End { lost, .. } = follow.events.recv_timeout(WAIT).unwrap() {
            assert!(lost.is_some());
            break;
        }
    }
}

#[test]
fn a_refused_new_upload_is_not_blamed_on_another_file() {
    let env = Env::new(ServerOptions::default());
    let session = env.login().session;
    let sftp = session.sftp().wait().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("note");
    std::fs::write(&local, b"mine").unwrap();
    env.server.state.deny_rename.store(true, Ordering::SeqCst);
    let remote = format!("{HOME}/note");
    let refused = sftp.upload_new(&local, &remote).wait();
    assert!(matches!(refused, Err(SshError::Sftp(_))), "{refused:?}");
    assert_eq!(env.server.state.fs.lock().unwrap().file(&remote), None);
}

#[test]
fn transfer_new_names_are_exclusive_and_interrupted_downloads_clean_up() {
    let env = Env::new(ServerOptions::default());
    let session = env.login().session;
    let sftp = session.sftp().wait().unwrap();
    let remote = format!("{HOME}/large.bin");
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("large.bin");
    std::fs::write(&local, megabytes(12)).unwrap();
    // macOS may also create an AppleDouble sidecar on exFAT.
    let names = || {
        dir.path()
            .read_dir()
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let original = names();
    let mut upload = sftp.upload_new(&local, &remote);
    assert!(matches!(
        upload.events.recv_timeout(WAIT),
        Ok(TransferEvent::Progress { .. })
    ));
    env.server
        .state
        .fs
        .lock()
        .unwrap()
        .add_file(&remote, b"late");
    assert_eq!(upload.wait(), Err(SshError::Appeared("large.bin".into())));
    assert_eq!(
        env.server.state.fs.lock().unwrap().file(&remote),
        Some(b"late".as_slice())
    );
    env.server
        .state
        .fs
        .lock()
        .unwrap()
        .add_file(&remote, &megabytes(12));
    std::fs::remove_file(&local).unwrap();
    let mut download = sftp.download_new(&remote, &local);
    assert!(matches!(
        download.events.recv_timeout(WAIT),
        Ok(TransferEvent::Progress { .. })
    ));
    std::fs::write(&local, b"late").unwrap();
    assert_eq!(download.wait(), Err(SshError::Appeared("large.bin".into())));
    for cut in [false, true] {
        let mut download = sftp.download(&remote, &local);
        assert!(matches!(
            download.events.recv_timeout(WAIT),
            Ok(TransferEvent::Progress { .. })
        ));
        if cut {
            env.server.state.kill_connections();
        } else {
            download.cancel();
        }
        assert!(download.wait().is_err());
        assert_eq!(std::fs::read(&local).unwrap(), b"late");
        assert_eq!(names(), original);
    }
}

#[cfg(unix)]
#[test]
fn download_respects_umask() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new(ServerOptions::default());
    let session = env.login().session;
    let sftp = session.sftp().wait().unwrap();
    let remote = format!("{HOME}/file");
    env.server
        .state
        .fs
        .lock()
        .unwrap()
        .add_file(&remote, b"text");
    let local = env.path("download");
    let ordinary = env.path("ordinary");
    std::fs::write(&ordinary, b"text").unwrap();
    sftp.download_new(&remote, &local).wait().unwrap();
    let mode = |path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(local), mode(ordinary));
}

#[test]
fn download_accepts_a_growing_log() {
    let env = Env::new(ServerOptions {
        append_on_open: true,
        ..Default::default()
    });
    let session = env.login().session;
    let sftp = session.sftp().wait().unwrap();
    let remote = format!("{HOME}/log");
    env.server
        .state
        .fs
        .lock()
        .unwrap()
        .add_file(&remote, b"start");
    let local = env.path("log");
    sftp.download_new(&remote, &local).wait().unwrap();
    assert_eq!(std::fs::read(local).unwrap(), b"start plus");
}
