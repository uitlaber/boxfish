//! A tunnel of the window through a real OpenSSH server on this machine.
//!
//! Skipped unless `BOXFISH_SSHD` holds the full path to `sshd`:
//!
//! ```text
//! BOXFISH_SSHD=/path/to/sshd cargo test -p boxfish real_sshd -- --ignored --nocapture
//! ```
//!
//! The server runs as the current user on 127.0.0.1 with its config and keys
//! in a temporary folder. Nothing is run in the shell it opens.

use crate::{
    session_tests::{connect, see, tabs, wait},
    tests::{host, open},
};
use boxfish_core::model::{AuthMethod, Tunnel};
use boxfish_tools::TunnelState;
use gpui_kit::{TestAppContext, test::TestWindowExt as _};
use russh::keys::{Algorithm, PrivateKey, ssh_key::LineEnding};
use std::{
    io::{Read as _, Write as _},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

fn slashes(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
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

fn free_port() -> u16 {
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    probe.local_addr().unwrap().port()
}

fn start(program: &Path, dir: &Path) -> (Sshd, u16) {
    write_key(&dir.join("host_key"));
    let user_key = write_key(&dir.join("user_key"));
    let authorized = user_key.public_key().to_openssh().unwrap();
    std::fs::write(dir.join("authorized_keys"), format!("{authorized}\n")).unwrap();
    let port = free_port();
    let config = dir.join("sshd.conf");
    std::fs::write(
        &config,
        format!(
            "Port {port}\nListenAddress 127.0.0.1\nHostKey \"{}\"\nAuthorizedKeysFile \"{}\"\n\
             PidFile \"{}\"\nPasswordAuthentication no\nKbdInteractiveAuthentication no\n",
            slashes(&dir.join("host_key")),
            slashes(&dir.join("authorized_keys")),
            slashes(&dir.join("sshd.pid")),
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
    (sshd, port)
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

fn echoes(port: u16) -> bool {
    let Ok(mut socket) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut back = [0; 4];
    socket.write_all(b"ping").is_ok() && socket.read_exact(&mut back).is_ok() && &back == b"ping"
}

#[gpui_kit::test]
#[ignore = "needs BOXFISH_SSHD=<full path to sshd>"]
fn real_sshd_tunnel_from_the_window(cx: &mut TestAppContext) {
    let Some(program) = std::env::var_os("BOXFISH_SSHD").map(PathBuf::from) else {
        eprintln!("skipped: set BOXFISH_SSHD to the full path of sshd to run this test");
        return;
    };
    let temp = tempfile::Builder::new()
        .prefix("boxfish-app-sshd-")
        .tempdir()
        .unwrap();
    let (_sshd, port) = start(&program, temp.path());
    let mut server = host("real", "real sshd", "127.0.0.1", "");
    server.port = port;
    server.user = std::env::var(if cfg!(windows) { "USERNAME" } else { "USER" }).unwrap();
    server.auth = AuthMethod::Key;
    server.key_path = temp.path().join("user_key").display().to_string();
    let opened = open(cx, vec![server]);
    let (local, echo) = (free_port(), echo_server());
    let app = opened.app.clone();
    opened.in_window(cx, |_, cx| {
        app.update(cx, |app, cx| {
            app.store.as_mut().unwrap().tunnels = vec![Tunnel {
                id: "t".into(),
                name: "База".into(),
                host_id: "real".into(),
                local_port: local,
                remote_host: "127.0.0.1".into(),
                remote_port: echo,
                autostart: true,
            }];
            app.sync_tools(cx);
        })
    });

    // The usual connection screen: the new key is shown and trusted by hand.
    connect(&opened, cx, "real");
    wait(&opened, cx, "the host key question", |opened, cx| {
        see(opened, cx, 0, |tab| tab.ask.is_some())
    });
    opened.in_window(cx, |window, cx| window.click("trust-key", cx));
    wait(&opened, cx, "the shell", |opened, cx| {
        see(opened, cx, 0, |tab| tab.is_live())
    });
    let tunnels = opened.read(cx, |app| app.tunnels.clone()).unwrap();
    wait(&opened, cx, "the tunnel", |_, cx| {
        matches!(
            tunnels.read_with(cx, |tunnels, _| tunnels.state("t")),
            TunnelState::Working { .. }
        )
    });
    assert!(echoes(local));

    // The tunnel stays after its tab, and goes with its host.
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.close_tab(0, window, cx));
        window.render_frame(cx);
        window.click("ok", cx);
    });
    wait(&opened, cx, "the tab to close", |opened, cx| {
        tabs(opened, cx).0 == 0
    });
    assert!(echoes(local));
    let app = opened.app.clone();
    opened.in_window(cx, |_, cx| {
        app.update(cx, |app, cx| {
            app.store.as_mut().unwrap().remove_host("real").unwrap();
            app.hosts_edited(cx);
        })
    });
    wait(&opened, cx, "the port to close", |_, _| !echoes(local));
}
