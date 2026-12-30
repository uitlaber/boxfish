//! The panel and the editor against a real OpenSSH server on this machine.
//!
//! Skipped unless `BOXFISH_SSHD` holds the full path to `sshd`:
//!
//! ```text
//! BOXFISH_SSHD=/path/to/sshd cargo test -p boxfish-files real_sshd -- --ignored --nocapture
//! ```
//!
//! The server runs as the current user on 127.0.0.1 with its config and keys
//! in a temporary folder, and only files inside that folder are touched. The
//! permission checks use `icacls` and therefore run on Windows only.

use crate::TransferState;
#[cfg(windows)]
use crate::tests::click;
use crate::tests::{answer, open_editor_on, open_panel_on, press, shown, wait};
use boxfish_core::model::{AuthMethod, Host};
use boxfish_core::ssh::{self, ConnectEvent, ConnectOptions, Session, Sftp, known_hosts};
use gpui_kit::TestAppContext;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn slashes(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

/// The path as the server's SFTP names it.
fn remote_path(path: &Path) -> String {
    match cfg!(windows) {
        true => format!("/{}", slashes(path)),
        false => slashes(path),
    }
}

/// One `sshd -d`: it serves a single connection.
struct Sshd(Child);

impl Drop for Sshd {
    fn drop(&mut self) {
        // The server and the session processes it started, nothing else.
        #[cfg(windows)]
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &self.0.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn write_key(path: &Path) -> PrivateKey {
    let key = PrivateKey::random(&mut russh::keys::key::safe_rng(), Algorithm::Ed25519).unwrap();
    std::fs::write(path, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
    key
}

fn start(program: &Path, dir: &Path) -> (Sshd, Session, Sftp) {
    let host_key = write_key(&dir.join("host_key"));
    let user_key = write_key(&dir.join("user_key"));
    let authorized = user_key.public_key().to_openssh().unwrap();
    std::fs::write(dir.join("authorized_keys"), format!("{authorized}\n")).unwrap();
    let port = {
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        probe.local_addr().unwrap().port()
    };
    let sftp_server = program.with_file_name(if cfg!(windows) {
        "sftp-server.exe"
    } else {
        "sftp-server"
    });
    let config = dir.join("sshd.conf");
    std::fs::write(
        &config,
        format!(
            "Port {port}\nListenAddress 127.0.0.1\nHostKey \"{}\"\nAuthorizedKeysFile \"{}\"\n\
             PidFile \"{}\"\nPasswordAuthentication no\nKbdInteractiveAuthentication no\n\
             Subsystem sftp \"{}\"\n",
            slashes(&dir.join("host_key")),
            slashes(&dir.join("authorized_keys")),
            slashes(&dir.join("sshd.pid")),
            slashes(&sftp_server),
        ),
    )
    .unwrap();
    let mut child = Command::new(program)
        .arg("-d")
        .arg("-f")
        .arg(&config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("sshd did not start");
    let log = Arc::new(Mutex::new(String::new()));
    let (mut stderr, sink) = (child.stderr.take().unwrap(), log.clone());
    std::thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(read @ 1..) = stderr.read(&mut buffer) {
            let text = String::from_utf8_lossy(&buffer[..read]).into_owned();
            sink.lock().unwrap().push_str(&text);
        }
    });
    let sshd = Sshd(child);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !log.lock().unwrap().contains("Server listening on") {
        assert!(Instant::now() < deadline, "{}", log.lock().unwrap());
        std::thread::sleep(Duration::from_millis(50));
    }

    let known = dir.join("known_hosts");
    known_hosts::learn(&known, "127.0.0.1", port, host_key.public_key()).unwrap();
    let mut host = Host::new("real sshd", "127.0.0.1");
    host.port = port;
    host.user = std::env::var(if cfg!(windows) { "USERNAME" } else { "USER" }).unwrap();
    host.auth = AuthMethod::Key;
    host.key_path = dir.join("user_key").display().to_string();
    let options = ConnectOptions {
        known_hosts: Some(known),
        ssh_dir: Some(dir.join("no-default-keys")),
        use_agent: false,
        detect_os: false,
        ..ConnectOptions::default()
    };
    let mut connecting = ssh::connect(&host, options);
    let session = loop {
        match connecting.events.recv_blocking() {
            Some(ConnectEvent::Connected(connected)) => break connected.session,
            Some(ConnectEvent::Failed(error)) => {
                panic!("{error}\n{}", log.lock().unwrap())
            }
            Some(_) => {}
            None => panic!("the connection ended without a result"),
        }
    };
    let sftp = session.sftp().wait().unwrap();
    (sshd, session, sftp)
}

#[cfg(windows)]
fn icacls(path: &Path, args: &[&str]) {
    let status = Command::new("icacls")
        .arg(path)
        .args(args)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "icacls {args:?}");
}

fn finished(states: &[TransferState]) -> bool {
    !states.is_empty() && states.iter().all(|s| *s != TransferState::Running)
}

#[gpui_kit::test]
#[ignore = "needs BOXFISH_SSHD=<full path to sshd>"]
fn real_sshd_files_and_editor(cx: &mut TestAppContext) {
    let Some(program) = std::env::var_os("BOXFISH_SSHD").map(PathBuf::from) else {
        eprintln!("skipped: set BOXFISH_SSHD to the full path of sshd to run this test");
        return;
    };
    let temp = tempfile::Builder::new()
        .prefix("boxfish-files-sshd-")
        .tempdir()
        .unwrap();
    let root = temp.path().join("root");
    let outside = temp.path().join("local");
    for dir in ["root/many", "root/old/deep", "local/site/a", "local/saved"] {
        std::fs::create_dir_all(temp.path().join(dir)).unwrap();
    }
    for n in 0..10_000 {
        std::fs::write(root.join(format!("many/file-{n:05}")), b"").unwrap();
    }
    std::fs::write(root.join("note.txt"), b"\xef\xbb\xbfone\r\ntwo\r\n").unwrap();
    std::fs::write(root.join("old/deep/x"), b"x").unwrap();
    std::fs::write(outside.join("site/a/page.html"), b"<p>").unwrap();
    std::fs::write(outside.join("one.bin"), vec![5; 2 * 1024 * 1024]).unwrap();

    let (_sshd, _session, sftp) = start(&program, temp.path());
    let remote = remote_path(&root);
    let panel = open_panel_on(cx, sftp.clone(), &remote, false);

    // Listing, also of a very large folder.
    assert_eq!(panel.names(cx), ["many", "old", "note.txt"]);
    panel.row(cx, &format!("{remote}/many"));
    wait(cx, "10 000 names", |cx| panel.names(cx).len() == 10_003);
    panel.row(cx, &format!("{remote}/many"));
    eprintln!("listing, 10000 files: ok");

    // Editing and saving.
    let editor = open_editor_on(cx, sftp.clone(), &format!("{remote}/note.txt"));
    editor.type_and_save(cx, "new ");
    wait(cx, "the save or a question", |cx| {
        !editor.dirty(cx) || shown(cx, editor.window, "in-place")
    });
    if editor.dirty(cx) {
        eprintln!("edit: safe replace refused, writing in place");
        answer(cx, editor.window, "in-place");
        wait(cx, "the save", |cx| !editor.dirty(cx));
    }
    assert_eq!(
        std::fs::read(root.join("note.txt")).unwrap(),
        b"\xef\xbb\xbfnew one\r\ntwo\r\n"
    );
    eprintln!("edit with save: ok");

    // Upload of a file and a folder.
    panel.upload(cx, outside.join("one.bin"), &remote);
    panel.upload(cx, outside.join("site"), &remote);
    wait(cx, "the uploads", |cx| {
        let states = panel.states(cx);
        states.len() == 2 && finished(&states)
    });
    assert_eq!(panel.states(cx), [TransferState::Done, TransferState::Done]);
    assert_eq!(std::fs::read(root.join("one.bin")).unwrap().len(), 2 << 20);
    assert_eq!(
        std::fs::read(root.join("site/a/page.html")).unwrap(),
        b"<p>"
    );
    eprintln!("upload of a file and a folder: ok");

    // Download of both.
    wait(cx, "the new rows", |cx| {
        panel.names(cx).contains(&"site".to_string())
    });
    panel.row(cx, &format!("{remote}/one.bin"));
    let saved = outside.join("saved");
    panel.download(cx, saved.clone());
    panel.row(cx, &format!("{remote}/site"));
    panel.download(cx, saved.clone());
    wait(cx, "the downloads", |cx| finished(&panel.states(cx)));
    assert_eq!(std::fs::read(saved.join("one.bin")).unwrap().len(), 2 << 20);
    assert_eq!(
        std::fs::read(saved.join("site/a/page.html")).unwrap(),
        b"<p>"
    );
    eprintln!("download of a file and a folder: ok");

    // Deleting a folder that is not empty.
    panel.row(cx, &format!("{remote}/old"));
    press(cx, panel.window, "delete");
    answer(cx, panel.window, "delete");
    wait(cx, "the deletion", |_| !root.join("old").exists());
    eprintln!("delete of a folder: ok");

    #[cfg(windows)]
    {
        let user = std::env::var("USERNAME").unwrap();
        for dir in ["closed", "locked", "sticky"] {
            std::fs::create_dir(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("locked/fixed.txt"), b"fixed").unwrap();
        std::fs::write(root.join("sticky/pinned"), b"pinned").unwrap();
        // Restored before the folder is removed, whatever happens.
        struct Reset(PathBuf);
        impl Drop for Reset {
            fn drop(&mut self) {
                icacls(&self.0, &["/reset", "/T", "/Q"]);
            }
        }
        let _reset = Reset(root.clone());
        icacls(&root.join("closed"), &["/deny", &format!("{user}:(RD)")]);
        icacls(
            &root.join("locked/fixed.txt"),
            &["/deny", &format!("{user}:(WD,AD)")],
        );
        icacls(&root.join("locked"), &["/deny", &format!("{user}:(WD,AD)")]);
        icacls(
            &root.join("sticky/pinned"),
            &["/deny", &format!("{user}:(DE)")],
        );
        icacls(&root.join("sticky"), &["/deny", &format!("{user}:(DC)")]);
        click(cx, panel.window, "files-refresh");
        wait(cx, "the new folders", |cx| {
            panel.names(cx).contains(&"sticky".to_string())
        });

        panel.row(cx, &format!("{remote}/closed"));
        wait(cx, "the refusal to list", |cx| {
            shown(cx, panel.window, format!("note:{remote}/closed"))
        });
        eprintln!("no right to list: shown in the tree");

        let locked = open_editor_on(cx, sftp.clone(), &format!("{remote}/locked/fixed.txt"));
        locked.type_and_save(cx, "no ");
        wait(cx, "the question or the error", |cx| {
            shown(cx, locked.window, "in-place") || shown(cx, locked.window, "editor-error")
        });
        if shown(cx, locked.window, "in-place") {
            answer(cx, locked.window, "in-place");
        }
        wait(cx, "the error", |cx| {
            shown(cx, locked.window, "editor-error")
        });
        let message = locked
            .editor
            .read_with(cx, |e, _| e.error().cloned())
            .unwrap();
        assert!(locked.dirty(cx));
        assert_eq!(
            std::fs::read(root.join("locked/fixed.txt")).unwrap(),
            b"fixed"
        );
        eprintln!("no right to write: {message}");

        panel.upload(cx, outside.join("one.bin"), &format!("{remote}/locked"));
        wait(cx, "the refused upload", |cx| {
            matches!(panel.states(cx).last(), Some(TransferState::Failed(_)))
        });
        assert!(!root.join("locked/one.bin").exists());
        eprintln!("no right to upload: {:?}", panel.states(cx).last());

        panel.row(cx, &format!("{remote}/sticky"));
        press(cx, panel.window, "delete");
        answer(cx, panel.window, "delete");
        wait(cx, "the refused delete", |cx| {
            let states = panel.states(cx);
            finished(&states) && matches!(states.last(), Some(TransferState::Failed(_)))
        });
        assert!(root.join("sticky/pinned").exists());
        eprintln!("no right to delete: {:?}", panel.states(cx).last());
    }
}
