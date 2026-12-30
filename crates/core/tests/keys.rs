//! The keys Boxfish keeps: reading, storing, signing in and installing.

mod common;

use boxfish_core::kept::{self, KeptKeys, KeyError, NewKind};
use boxfish_core::model::{AuthMethod, Host};
use boxfish_core::secrets::Secret;
use boxfish_core::ssh::{
    ConnectEvent, ConnectOptions, Connected, Connecting, Installed, Jump, Saved, SecretKind,
    SecretPrompt, SecretText, SshError, connect, install_key, known_hosts,
};
use boxfish_core::store::Store;
use common::store::{FakeStore, Mood};
use common::{ServerOptions, TestServer, USER, local_sh, new_key};
use data_encoding::{BASE64, HEXLOWER};
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

const WORD: &str = "open sesame";

fn secret(text: &str) -> SecretText {
    SecretText::from(text)
}

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    fs::read_to_string(path.join(name)).unwrap()
}

fn openssh(key: &PrivateKey, password: Option<&str>) -> String {
    let key = match password {
        Some(password) => key
            .encrypt(&mut russh::keys::key::safe_rng(), password)
            .unwrap(),
        None => key.clone(),
    };
    key.to_openssh(LineEnding::LF).unwrap().to_string()
}

fn fingerprint(key: &PrivateKey) -> String {
    key.fingerprint(Default::default()).to_string()
}

/// A PPK of version 2, as old PuTTYgen wrote it.
fn ppk(key: &PrivateKey, password: Option<&str>) -> String {
    use ring::{digest, hmac};
    fn string(out: &mut Vec<u8>, data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(data);
    }
    fn sha1(parts: &[&[u8]]) -> Vec<u8> {
        let data = parts.concat();
        digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, &data)
            .as_ref()
            .to_vec()
    }
    fn lines(data: &[u8]) -> String {
        let text = BASE64.encode(data);
        let lines: Vec<&str> = text
            .as_bytes()
            .chunks(64)
            .map(|line| std::str::from_utf8(line).unwrap())
            .collect();
        format!("{}\n{}", lines.len(), lines.join("\n"))
    }
    let pair = key.key_data().ed25519().expect("an Ed25519 key");
    let public = key.public_key().to_bytes().unwrap();
    let mut private = Vec::new();
    string(&mut private, pair.private.as_ref());
    let cipher = match password {
        Some(_) => "aes256-cbc",
        None => "none",
    };
    if password.is_some() {
        private.resize(private.len().next_multiple_of(16), 7);
    }
    let comment = "made for a test";
    let mut checked = Vec::new();
    for part in [
        b"ssh-ed25519".as_slice(),
        cipher.as_bytes(),
        comment.as_bytes(),
        &public,
        &private,
    ] {
        string(&mut checked, part);
    }
    let word = password.unwrap_or_default().as_bytes();
    let mac_key = sha1(&[b"putty-private-key-file-mac-key", word]);
    let mac_key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &mac_key);
    let mac = HEXLOWER.encode(hmac::sign(&mac_key, &checked).as_ref());
    if password.is_some() {
        use aes::cipher::{BlockModeEncrypt, KeyIvInit, block_padding::NoPadding};
        let mut aes_key = sha1(&[&[0; 4], word]);
        aes_key.extend(sha1(&[&[0, 0, 0, 1], word]));
        let length = private.len();
        cbc::Encryptor::<aes::Aes256>::new_from_slices(&aes_key[..32], &[0; 16])
            .unwrap()
            .encrypt_padded::<NoPadding>(&mut private, length)
            .unwrap();
    }
    format!(
        "PuTTY-User-Key-File-2: ssh-ed25519\nEncryption: {cipher}\nComment: {comment}\n\
         Public-Lines: {}\nPrivate-Lines: {}\nPrivate-MAC: {mac}\n",
        lines(&public),
        lines(&private)
    )
}

#[test]
fn every_cipher_of_the_old_form_opens_with_its_password_alone() {
    let mut rsa = Vec::new();
    for name in [
        "pem_rsa_aes128",
        "pem_rsa_aes192",
        "pem_aes256",
        "pem_des3",
        "pem_ec",
    ] {
        let text = secret(&fixture(name));
        assert_eq!(
            kept::inspect(&text, None),
            Err(KeyError::NeedsPassword),
            "{name}"
        );
        let info = kept::inspect(&text, Some(&secret(WORD))).expect(name);
        assert!(info.locked, "{name}");
        if name.starts_with("pem_rsa") {
            assert_eq!(info.kind_text(), "RSA 2048");
            rsa.push(info.fingerprint);
        } else if name == "pem_ec" {
            assert!(info.kind_text().starts_with("ECDSA "), "{info:?}");
        }
        // A few of so many get past the padding of CBC.
        for n in 0..600 {
            let wrong = secret(&format!("guess {n}"));
            assert_eq!(
                kept::inspect(&text, Some(&wrong)),
                Err(KeyError::WrongPassword),
                "{name}, {n}"
            );
        }
    }
    assert_eq!(rsa[0], rsa[1], "one key behind two ciphers");

    let other = secret(&fixture("pem_rsa_camellia"));
    let Err(KeyError::NotAKey(why)) = kept::inspect(&other, Some(&secret(WORD))) else {
        panic!("camellia was read");
    };
    assert!(why.contains("не поддерживается"), "{why}");
}

#[test]
fn every_other_format_is_read_and_tells_a_wrong_password() {
    let key = new_key(Algorithm::Ed25519);
    let mut pkcs8 = Vec::new();
    russh::keys::encode_pkcs8_pem(&key, &mut pkcs8).unwrap();
    let mut locked_pkcs8 = Vec::new();
    russh::keys::encode_pkcs8_pem_encrypted(&key, WORD.as_bytes(), 16, &mut locked_pkcs8).unwrap();
    for (text, locked) in [
        (openssh(&key, None), false),
        (openssh(&key, Some(WORD)), true),
        (String::from_utf8(pkcs8).unwrap(), false),
        (String::from_utf8(locked_pkcs8).unwrap(), true),
        (ppk(&key, None), false),
        (ppk(&key, Some(WORD)), true),
    ] {
        let info = kept::inspect(&secret(&text), Some(&secret(WORD))).expect(&text);
        assert_eq!(info.fingerprint, fingerprint(&key), "{text}");
        assert_eq!(info.locked, locked, "{text}");
        if locked {
            assert_eq!(
                kept::inspect(&secret(&text), Some(&secret("guess"))),
                Err(KeyError::WrongPassword),
                "{text}"
            );
            assert_eq!(
                kept::inspect(&secret(&text), None),
                Err(KeyError::NeedsPassword)
            );
        }
    }
}

#[test]
fn pasted_text_is_forgiven_its_shape_and_told_what_else_it_is() {
    let key = new_key(Algorithm::Ed25519);
    let text = openssh(&key, None);
    let messy = format!(
        "\u{feff}\r\n  \r\n{}",
        text.trim_end().replace('\n', "  \r\n   ")
    );
    for shape in [
        messy,
        text.trim_end().to_string(),
        format!("\n\n{text}\n\n"),
    ] {
        let info = kept::inspect(&secret(&shape), None).expect(&shape);
        assert_eq!(info.fingerprint, fingerprint(&key));
    }
    let pem = fixture("pem_rsa_aes128").replace('\n', "\r\n  ");
    kept::inspect(&secret(&pem), Some(&secret(WORD))).unwrap();

    let public = key.public_key().to_openssh().unwrap();
    for text in [
        public.clone(),
        "-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----\n".into(),
        "---- BEGIN SSH2 PUBLIC KEY ----\nAAAA\n---- END SSH2 PUBLIC KEY ----\n".into(),
    ] {
        assert_eq!(
            kept::inspect(&secret(&text), None),
            Err(KeyError::PublicKey),
            "{text}"
        );
    }
    for text in [
        public.replacen("ssh-ed25519", "ssh-ed25519-cert-v01@openssh.com", 1),
        "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n".into(),
    ] {
        assert_eq!(
            kept::inspect(&secret(&text), None),
            Err(KeyError::Certificate),
            "{text}"
        );
    }
    for text in ["", "hello", "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n"] {
        assert!(
            matches!(
                kept::inspect(&secret(text), None),
                Err(KeyError::NotAKey(_))
            ),
            "{text}"
        );
    }
}

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn a_saved_file_is_the_text_that_was_added() {
    let data = Data::new();
    // The empty line after the headers of a PEM file must survive.
    let text = fixture("pem_aes256").replace("\r\n", "\n");
    assert!(text.contains("\n\n"));
    for (name, pasted) in [("unix", text.clone()), ("dos", text.replace('\n', "\r\n"))] {
        let added = data
            .keys
            .add(name, &secret(&pasted), Some(&secret(WORD)), None)
            .unwrap();
        let out = data.dir.path().join(name);
        data.keys.save_to(&added.key.id, &out).unwrap();
        assert_eq!(fs::read_to_string(out).unwrap(), text, "{name}");
    }
}

struct Data {
    dir: tempfile::TempDir,
    keys: KeptKeys,
}

impl Data {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let keys = KeptKeys::new(dir.path());
        Self { dir, keys }
    }

    fn add(&self, name: &str, key: &PrivateKey) -> String {
        let text = secret(&openssh(key, None));
        self.keys.add(name, &text, None, None).unwrap().key.id
    }

    fn files(&self) -> Vec<PathBuf> {
        let folder = self.dir.path().join("keys");
        fs::read_dir(folder)
            .map(|entries| entries.map(|e| e.unwrap().path()).collect())
            .unwrap_or_default()
    }
}

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn a_kept_key_is_sealed_listed_renamed_saved_and_deleted() {
    let data = Data::new();
    assert!(data.keys.list().unwrap().keys.is_empty());
    let key = new_key(Algorithm::Ed25519);
    let text = openssh(&key, Some(WORD));
    let store = FakeStore::new(Mood::Answers);
    let keys = data.keys.clone();
    let (added, again) = std::thread::scope(|scope| {
        // The store is never called from the thread of the window.
        scope
            .spawn(|| {
                let pasted = secret(&text.replace('\n', "\r\n"));
                let word = secret(WORD);
                let added = keys.add(" Work ", &pasted, Some(&word), Some(&*store));
                let other = secret(&openssh(&key, None));
                let again = keys.add("Twice", &other, None, Some(&*store));
                (added.unwrap(), again.unwrap())
            })
            .join()
            .unwrap()
    });
    assert!(!added.existing && added.password_not_saved.is_none());
    assert_eq!((added.key.name.as_str(), added.key.locked), ("Work", true));
    assert!(added.key.id.starts_with("key-"));
    assert_eq!(
        store.kept(&added.key.id, Secret::Passphrase).as_deref(),
        Some(WORD)
    );
    assert!(again.existing);
    assert_eq!(again.key, added.key);
    assert_eq!(
        data.keys.list().unwrap().keys,
        std::slice::from_ref(&added.key)
    );

    // Neither the text of the key nor its password is on the disk.
    let files = data.files();
    assert_eq!(files.len(), 1);
    let stored = fs::read_to_string(&files[0]).unwrap();
    assert!(!stored.contains("PRIVATE KEY") && !stored.contains(WORD));
    let body = text.lines().nth(2).unwrap();
    assert!(!stored.contains(body) && !stored.contains(&BASE64.encode(body.as_bytes())));
    assert!(!format!("{added:?}").contains(body));

    let renamed = data.keys.rename(&added.key.id, "Stage").unwrap();
    assert_eq!(renamed.name, "Stage");
    assert!(renamed.public_line().starts_with("ssh-ed25519 AAAA"));
    assert!(renamed.public_line().ends_with(" Stage"));

    let saved = data.dir.path().join("out");
    data.keys.save_to(&added.key.id, &saved).unwrap();
    assert_eq!(fs::read_to_string(&saved).unwrap(), text);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&saved).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    fs::write(&saved, "mine").unwrap();
    assert_eq!(
        data.keys.save_to(&added.key.id, &saved),
        Err(KeyError::Exists(saved.clone()))
    );
    assert_eq!(fs::read_to_string(&saved).unwrap(), "mine");
    assert_eq!(kept::read_file(&saved).unwrap().expose(), "mine");

    let id = added.key.id.clone();
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let wanted = Default::default();
                assert!(data.keys.password_saved(&id, &*store, &wanted).unwrap());
                data.keys.forget_password(&id, &*store).unwrap();
                assert!(!data.keys.password_saved(&id, &*store, &wanted).unwrap());
                assert_eq!(
                    data.keys.save_password(&id, &secret("guess"), &*store),
                    Err(KeyError::WrongPassword)
                );
                assert_eq!(store.kept(&id, Secret::Passphrase), None);
                data.keys
                    .save_password(&id, &secret(WORD), &*store)
                    .unwrap();
                data.keys.delete(&id, &*store).unwrap();
            })
            .join()
            .unwrap();
    });
    assert_eq!(store.kept(&id, Secret::Passphrase), None);
    assert!(data.files().is_empty());
    assert_eq!(data.keys.get(&id), Err(KeyError::Gone));
    assert_eq!(data.keys.get("../../hosts"), Err(KeyError::Gone));
}

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn a_damaged_key_hides_no_other_and_is_not_written_over() {
    let data = Data::new();
    let good = data.add("Good", &new_key(Algorithm::Ed25519));
    let bad = data.add("Bad", &new_key(Algorithm::Ed25519));
    let file = data.dir.path().join("keys").join(format!("{bad}.json"));
    fs::write(&file, "{oops").unwrap();
    assert_eq!(data.keys.get(&bad), Err(KeyError::Damaged));

    let listing = data.keys.list().unwrap();
    assert_eq!(listing.keys.len(), 1);
    assert_eq!(listing.keys[0].id, good);
    assert_eq!(listing.damaged.len(), 1);
    assert_eq!(fs::read_to_string(&listing.damaged[0]).unwrap(), "{oops");
    // It stays aside and is still spoken of.
    assert_eq!(data.keys.list().unwrap(), listing);
    assert_eq!(data.keys.get(&bad), Err(KeyError::Damaged));
    data.add("New", &new_key(Algorithm::Ed25519));
    assert_eq!(fs::read_to_string(&listing.damaged[0]).unwrap(), "{oops");
}

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn new_keys_are_of_openssh_and_locked_when_asked() {
    let data = Data::new();
    let plain = data
        .keys
        .generate("Plain", NewKind::Ed25519, None, None)
        .unwrap()
        .key;
    assert_eq!(
        (plain.kind_text().as_str(), plain.locked),
        ("Ed25519", false)
    );
    let word = secret(WORD);
    let big = data
        .keys
        .generate("Big", NewKind::Rsa4096, Some(&word), None)
        .unwrap()
        .key;
    assert_eq!((big.kind_text().as_str(), big.locked), ("RSA 4096", true));
    let out = data.dir.path().join("big");
    data.keys.save_to(&big.id, &out).unwrap();
    let text = fs::read_to_string(&out).unwrap();
    assert!(text.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----\n"));
    let key = PrivateKey::from_openssh(&text).unwrap();
    assert!(key.is_encrypted());
    assert_eq!(fingerprint(&key.decrypt(WORD).unwrap()), big.fingerprint);
    assert_eq!(
        data.keys.generate(" ", NewKind::Ed25519, None, None),
        Err(KeyError::NoName)
    );
}

#[test]
fn hosts_of_older_versions_stay_as_they_were() {
    let dir = tempfile::tempdir().unwrap();
    let old = r#"{"hosts":[{"id":"h","name":"a","address":"a","key_path":"~/k"}]}"#;
    fs::write(dir.path().join("hosts.json"), old).unwrap();
    let (mut store, damaged) = Store::open(dir.path()).unwrap();
    assert!(damaged.is_empty());
    assert_eq!(store.hosts[0].key_id, None);
    assert_eq!(store.hosts[0].key_path, "~/k");
    store.save_hosts().unwrap();
    let saved = fs::read_to_string(dir.path().join("hosts.json")).unwrap();
    assert!(!saved.contains("key_id"), "{saved}");

    store.hosts[0].key_id = Some("key-1".into());
    let mut password = Host::new("b", "b");
    password.key_id = Some("key-1".into());
    password.auth = AuthMethod::Password;
    store.hosts.push(password);
    store.save_hosts().unwrap();
    let (again, _) = Store::open(dir.path()).unwrap();
    assert_eq!(again.hosts, store.hosts);
    let using: Vec<&str> = kept::hosts_using("key-1", &again.hosts)
        .iter()
        .map(|host| host.name.as_str())
        .collect();
    assert_eq!(using, ["a"]);
}

/// A server, a data folder and nothing of the real user.
struct Bench {
    data: Data,
    server: TestServer,
}

impl Bench {
    fn new(options: ServerOptions) -> Self {
        let bench = Self {
            data: Data::new(),
            server: TestServer::start(options),
        };
        fs::create_dir(bench.path("ssh")).unwrap();
        bench.trust(&bench.server);
        bench
    }

    fn path(&self, name: &str) -> PathBuf {
        self.data.dir.path().join(name)
    }

    fn trust(&self, server: &TestServer) {
        let key = server.state.options.host_keys[0].public_key();
        let file = self.path("known_hosts");
        known_hosts::learn(&file, "127.0.0.1", server.port, key).unwrap();
    }

    fn host(&self, key_id: &str) -> Host {
        let mut host = Host::new("test", "127.0.0.1");
        host.port = self.server.port;
        host.user = USER.into();
        host.key_id = Some(key_id.into());
        host
    }

    fn options(&self) -> ConnectOptions {
        ConnectOptions {
            known_hosts: Some(self.path("known_hosts")),
            ssh_dir: Some(self.path("ssh")),
            use_agent: false,
            detect_os: false,
            keys: Some(self.data.keys.clone()),
            timeout: Duration::from_secs(10),
            ..ConnectOptions::default()
        }
    }

    fn accepted(&self) -> usize {
        self.server.state.accepted.load(Ordering::SeqCst)
    }
}

/// The result and the questions; secrets are answered from the list.
fn drive(
    mut connecting: Connecting,
    answers: &[&str],
) -> (Result<Connected, SshError>, Vec<SecretPrompt>) {
    let mut answers: VecDeque<&str> = answers.iter().copied().collect();
    let mut asked = Vec::new();
    loop {
        let event = connecting.events.recv_timeout(Duration::from_secs(20));
        match event.expect("connecting stalled") {
            ConnectEvent::Secret(prompt) => {
                asked.push(prompt);
                let answer = answers.pop_front().map(SecretText::from);
                connecting.control.send_secret(answer);
            }
            ConnectEvent::HostKey(_) | ConnectEvent::Prompt(_) => panic!("unexpected question"),
            ConnectEvent::Connected(connected) => return (Ok(*connected), asked),
            ConnectEvent::Failed(error) => return (Err(error), asked),
            _ => {}
        }
    }
}

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn a_host_signs_in_with_its_kept_key_and_nothing_else() {
    let key = new_key(Algorithm::Ed25519);
    let other = new_key(Algorithm::Ed25519);
    let bench = Bench::new(ServerOptions {
        authorized: vec![key.public_key().clone(), other.public_key().clone()],
        ..ServerOptions::default()
    });
    // A default key that would let in, and a key file of the host.
    fs::write(bench.path("ssh/id_ed25519"), openssh(&other, None)).unwrap();
    let id = bench.data.add("Work", &key);
    let mut host = bench.host(&id);
    host.key_path = bench.path("ssh/id_ed25519").display().to_string();
    drive(connect(&host, bench.options()), &[]).0.unwrap();

    let stranger = bench.data.add("Stranger", &new_key(Algorithm::Ed25519));
    let refused = drive(connect(&bench.host(&stranger), bench.options()), &[]).0;
    assert_eq!(refused.err(), Some(SshError::KeyRejected));

    // A key that is gone: an error, before the server is even called.
    let before = bench.accepted();
    for options in [
        bench.options(),
        ConnectOptions {
            keys: None,
            ..bench.options()
        },
    ] {
        let mut host = bench.host("key-nobody");
        host.key_path.clear();
        let gone = drive(connect(&host, options), &[]).0;
        assert_eq!(gone.err(), Some(SshError::KeptKeyGone));
    }
    assert_eq!(bench.accepted(), before);
}

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn the_password_of_a_kept_key_is_saved_once_under_the_key() {
    let key = new_key(Algorithm::Ed25519);
    let bench = Bench::new(ServerOptions {
        authorized: vec![key.public_key().clone()],
        ..ServerOptions::default()
    });
    let text = secret(&openssh(&key, Some(WORD)));
    let word = secret(WORD);
    let added = bench.data.keys.add("Work", &text, Some(&word), None);
    let id = added.unwrap().key.id;
    let with = |store: &Arc<FakeStore>, patience| ConnectOptions {
        saved: Some(Saved {
            store: store.clone(),
            skip: None,
            patience,
        }),
        ..bench.options()
    };

    let store = FakeStore::new(Mood::Answers).with(&id, Secret::Passphrase, WORD);
    let (result, asked) = drive(connect(&bench.host(&id), with(&store, None)), &[]);
    result.unwrap();
    assert!(asked.is_empty());
    assert_eq!(store.calls(), [format!("get {id}/Passphrase")]);

    let empty = FakeStore::new(Mood::Answers);
    let options = with(&empty, None);
    let (result, asked) = drive(connect(&bench.host(&id), options.clone()), &["guess", WORD]);
    result.unwrap();
    assert!(!format!("{asked:?} {options:?}").contains(WORD));
    let kind = SecretKind::Passphrase {
        key_path: "Work".into(),
        key_id: Some(id.clone()),
    };
    assert_eq!(asked.len(), 2);
    assert!(asked.iter().all(|prompt| prompt.kind == kind));
    let (result, _) = drive(connect(&bench.host(&id), options), &[]);
    assert_eq!(result.err(), Some(SshError::KeyEncrypted("Work".into())));

    // A store that does not answer: an agent's connection gives up.
    let silent = FakeStore::new(Mood::Silent);
    let options = with(&silent, Some(Duration::from_secs(2)));
    let (result, _) = drive(connect(&bench.host(&id), options), &[]);
    assert_eq!(result.err(), Some(SshError::StoreSilent(2)));
    silent.turn(Mood::Answers);
}

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn a_host_on_the_way_signs_in_with_its_kept_key() {
    let (first, second) = (new_key(Algorithm::Ed25519), new_key(Algorithm::Ed25519));
    let gate = Bench::new(ServerOptions {
        authorized: vec![first.public_key().clone()],
        ..ServerOptions::default()
    });
    let far = TestServer::start(ServerOptions {
        authorized: vec![second.public_key().clone()],
        ..ServerOptions::default()
    });
    gate.trust(&far);
    let mut jump = gate.host(&gate.data.add("Gate", &first));
    jump.name = "gateway".into();
    let mut host = gate.host(&gate.data.add("Far", &second));
    host.port = far.port;
    host.via = Some(jump.id.clone());
    let options = |jump: &Host| ConnectOptions {
        via: vec![Jump {
            host: jump.clone(),
            password: None,
            passphrase: None,
        }],
        ..gate.options()
    };
    drive(connect(&host, options(&jump)), &[]).0.unwrap();

    jump.key_id = Some("key-nobody".into());
    // A connection through the gateway may still be open.
    jump.id = "another".into();
    host.via = Some(jump.id.clone());
    let refused = drive(connect(&host, options(&jump)), &[]).0;
    let Some(SshError::Jump { error, .. }) = refused.err() else {
        panic!("the gateway let in");
    };
    assert_eq!(*error, SshError::KeptKeyGone);
}

/// A server with a POSIX shell and a home of its own.
struct Target {
    bench: Bench,
    home: tempfile::TempDir,
    host: Host,
    id: String,
}

impl Target {
    /// `None` on a computer without `sh`.
    fn new(name: &str) -> Option<Self> {
        if local_sh().is_none() {
            eprintln!("skipped: no POSIX shell on this computer");
            return None;
        }
        let home = tempfile::tempdir().unwrap();
        let bench = Bench::new(ServerOptions {
            sh_home: Some(home.path().to_path_buf()),
            ..ServerOptions::default()
        });
        let id = bench.data.add(name, &new_key(Algorithm::Ed25519));
        // The host itself keeps signing in with its password.
        let mut host = bench.host("unused");
        host.key_id = None;
        host.auth = AuthMethod::Password;
        Some(Self {
            bench,
            home,
            host,
            id,
        })
    }

    fn file(&self) -> PathBuf {
        self.home.path().join(".ssh/authorized_keys")
    }

    fn line(&self) -> String {
        self.bench.data.keys.get(&self.id).unwrap().public_line()
    }

    fn install_with(&self, options: ConnectOptions) -> Result<Installed, SshError> {
        let password = ConnectOptions {
            password: Some("correct horse".into()),
            ..options.clone()
        };
        let session = drive(connect(&self.host, password), &[]).0?.session;
        install_key(session, &self.host, &self.id, options).wait()
    }

    fn install(&self) -> Installed {
        self.install_with(self.bench.options()).unwrap()
    }
}

const WRITTEN: Installed = Installed {
    already: false,
    sign_in: Ok(()),
};
const THERE: Installed = Installed {
    already: true,
    sign_in: Ok(()),
};

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn a_key_is_installed_where_there_is_no_file_yet() {
    let Some(target) = Target::new("Work") else {
        return;
    };
    let before = target.host.clone();
    assert_eq!(target.install(), WRITTEN);
    let written = fs::read_to_string(target.file()).unwrap();
    assert_eq!(written, format!("{}\n", target.line()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: PathBuf| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(target.home.path().join(".ssh")), 0o700);
        assert_eq!(mode(target.file()), 0o600);
    }
    assert_eq!(target.install(), THERE);
    assert_eq!(fs::read_to_string(target.file()).unwrap(), written);
    assert_eq!(target.host, before);
}

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn what_the_file_held_stays_byte_for_byte() {
    for (held, joint) in [
        ("", ""),
        ("# mine\r\nssh-rsa AAAAold old\n\n", ""),
        ("ssh-rsa AAAAold no newline", "\n"),
    ] {
        let Some(target) = Target::new("Work") else {
            return;
        };
        fs::create_dir(target.home.path().join(".ssh")).unwrap();
        // A line that only speaks of the key does not let in.
        let comment = format!("# {}", target.line());
        let held = match held {
            "" => String::new(),
            held if joint.is_empty() => format!("{comment}\n{held}"),
            held => held.to_string(),
        };
        fs::write(target.file(), &held).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let open = fs::Permissions::from_mode(0o644);
            fs::set_permissions(target.file(), open).unwrap();
        }
        assert_eq!(target.install(), WRITTEN, "{held:?}");
        let after = fs::read_to_string(target.file()).unwrap();
        assert_eq!(after, format!("{held}{joint}{}\n", target.line()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(target.file()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o644);
        }
    }
}

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn a_key_already_there_with_options_is_not_added_again() {
    let Some(target) = Target::new("Work") else {
        return;
    };
    fs::create_dir(target.home.path().join(".ssh")).unwrap();
    let key = target.bench.data.keys.get(&target.id).unwrap().public_key;
    let held = format!("no-pty {key} other name");
    fs::write(target.file(), &held).unwrap();
    let done = target.install();
    assert!(done.already);
    assert_eq!(fs::read_to_string(target.file()).unwrap(), held);
}

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn a_hostile_name_adds_one_harmless_line() {
    let name = "a'; touch pwned; echo '\ncommand=\"id\" ssh-rsa $(touch pwned) `touch pwned` \\n";
    let Some(target) = Target::new(name) else {
        return;
    };
    assert_eq!(target.install(), WRITTEN);
    let written = fs::read_to_string(target.file()).unwrap();
    assert_eq!(written.lines().count(), 1, "{written}");
    assert!(written.starts_with("ssh-ed25519 AAAA"), "{written}");
    for bad in ['\'', '"', '$', '`', '\\', ';', '='] {
        let comment = written.trim_end().splitn(3, ' ').nth(2).unwrap();
        assert!(!comment.contains(bad), "{written}");
    }
    assert!(!target.home.path().join("pwned").exists());
}

#[test]
#[cfg(unix)]
fn a_linked_file_is_written_through() {
    let Some(target) = Target::new("Work") else {
        return;
    };
    fs::create_dir(target.home.path().join(".ssh")).unwrap();
    let real = target.home.path().join("real_keys");
    fs::write(&real, "").unwrap();
    std::os::unix::fs::symlink(&real, target.file()).unwrap();
    assert_eq!(target.install(), WRITTEN);
    assert!(fs::symlink_metadata(target.file()).unwrap().is_symlink());
    assert!(!fs::read_to_string(real).unwrap().is_empty());
}

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn writing_and_signing_in_are_told_apart() {
    let Some(target) = Target::new("Work") else {
        return;
    };
    // A locked key whose password nobody has: written, not checked.
    let key = new_key(Algorithm::Ed25519);
    let text = secret(&openssh(&key, Some(WORD)));
    let word = secret(WORD);
    let added = target
        .bench
        .data
        .keys
        .add("Locked", &text, Some(&word), None);
    let locked = Target {
        id: added.unwrap().key.id,
        ..target
    };
    let done = locked.install();
    assert!(!done.already);
    assert_eq!(done.sign_in, Err(SshError::KeyEncrypted("Locked".into())));
    let known = ConnectOptions {
        passphrase: Some(word),
        ..locked.bench.options()
    };
    assert_eq!(locked.install_with(known).unwrap(), THERE);

    // The connection leads somewhere else than the host now says.
    let password = ConnectOptions {
        password: Some("correct horse".into()),
        ..locked.bench.options()
    };
    let session = drive(connect(&locked.host, password), &[])
        .0
        .unwrap()
        .session;
    let mut moved = locked.host.clone();
    moved.user = "root".into();
    let other = install_key(session, &moved, &locked.id, locked.bench.options()).wait();
    assert!(
        matches!(other, Err(SshError::InstallFailed(_))),
        "{other:?}"
    );
}

#[test]
#[cfg(any(windows, target_os = "macos"))]
fn a_server_without_a_posix_shell_is_not_supported() {
    let bench = Bench::new(ServerOptions::default());
    let id = bench.data.add("Work", &new_key(Algorithm::Ed25519));
    let mut host = bench.host(&id);
    host.auth = AuthMethod::Password;
    let options = ConnectOptions {
        password: Some("correct horse".into()),
        ..bench.options()
    };
    let session = drive(connect(&host, options), &[]).0.unwrap().session;
    let done = install_key(session, &host, &id, bench.options()).wait();
    assert_eq!(done, Err(SshError::InstallUnsupported));
}
