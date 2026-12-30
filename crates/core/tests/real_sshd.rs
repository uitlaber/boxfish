//! The SSH core against a real OpenSSH server on this machine.
//!
//! Skipped unless `BOXFISH_SSHD` holds the full path to `sshd`:
//!
//! ```text
//! BOXFISH_SSHD=/path/to/sshd cargo test -p boxfish-core --test real_sshd -- --ignored --nocapture
//! ```
//!
//! The server runs as the current user on 127.0.0.1 with a config, host key
//! and `authorized_keys` in a temporary folder. Nothing outside that folder
//! is read or written.

use boxfish_core::model::{AuthMethod, Host};
use boxfish_core::ssh::known_hosts;
use boxfish_core::ssh::{
    ConnectEvent, ConnectOptions, Connected, Events, ExecOptions, ForwardSpec, PtySize,
    SessionEvent, ShellEvent, SshError, connect,
};
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, EcdsaCurve, HashAlg, PrivateKey};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);
const PASSPHRASE: &str = "open sesame";

fn slashes(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}

fn new_key(algorithm: Algorithm) -> PrivateKey {
    PrivateKey::random(&mut russh::keys::key::safe_rng(), algorithm).unwrap()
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

/// One `sshd -d`: it serves a single connection as the current user.
struct Sshd {
    child: Child,
    port: u16,
    /// What the server printed. It keeps its own log file locked, so the
    /// text is taken from its error stream instead.
    log: Arc<Mutex<String>>,
}

impl Sshd {
    fn start(program: &Path, dir: &Path, name: &str) -> Self {
        let port = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        let sftp_server = program.with_file_name(if cfg!(windows) {
            "sftp-server.exe"
        } else {
            "sftp-server"
        });
        let config = dir.join(format!("{name}.conf"));
        let text = format!(
            "Port {port}\n\
             ListenAddress 127.0.0.1\n\
             HostKey \"{}\"\n\
             AuthorizedKeysFile \"{}\"\n\
             PidFile \"{}\"\n\
             PubkeyAuthentication yes\n\
             PasswordAuthentication no\n\
             KbdInteractiveAuthentication no\n\
             AllowTcpForwarding yes\n\
             Subsystem sftp \"{}\"\n",
            slashes(&dir.join("host_key")),
            slashes(&dir.join("authorized_keys")),
            slashes(&dir.join(format!("{name}.pid"))),
            slashes(&sftp_server),
        );
        std::fs::write(&config, text).unwrap();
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
        let mut sshd = Self { child, port, log };

        let deadline = Instant::now() + Duration::from_secs(20);
        while !sshd.log_text().contains("Server listening on") {
            if let Some(status) = sshd.child.try_wait().unwrap() {
                panic!("sshd exited at once ({status}):\n{}", sshd.log_text());
            }
            assert!(
                Instant::now() < deadline,
                "sshd is not listening:\n{}",
                sshd.log_text()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        sshd
    }

    fn log_text(&self) -> String {
        self.log.lock().unwrap().clone()
    }

    /// Stops this server and the session processes it started, nothing else.
    fn kill(&mut self) {
        #[cfg(windows)]
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &self.child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        // After `wait` the process id may belong to someone else, so the
        // tree is looked up only while the server is not yet waited for.
        #[cfg(unix)]
        if matches!(self.child.try_wait(), Ok(None)) {
            kill_tree(self.child.id());
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Sshd {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Kills `root` and everything it started. Newer OpenSSH keeps a connection
/// in a separate session process, which outlives the server. Each process is
/// frozen before its children are looked up, so it cannot start another one
/// or leave one without a parent meanwhile.
#[cfg(unix)]
fn kill_tree(root: u32) {
    let signal = |name: &str, pids: &[u32]| {
        let _ = Command::new("kill")
            .arg(name)
            .args(pids.iter().map(u32::to_string))
            .stderr(Stdio::null())
            .status();
    };
    let mut tree = vec![root];
    let mut found = vec![root];
    while !found.is_empty() {
        signal("-STOP", &found);
        let Ok(ps) = Command::new("ps")
            .args(["-A", "-o", "pid=", "-o", "ppid="])
            .output()
        else {
            break;
        };
        found = String::from_utf8_lossy(&ps.stdout)
            .lines()
            .filter_map(|line| {
                let mut ids = line.split_whitespace().map(str::parse::<u32>);
                let (pid, parent) = (ids.next()?.ok()?, ids.next()?.ok()?);
                (tree.contains(&parent) && !tree.contains(&pid)).then_some(pid)
            })
            .collect();
        tree.extend(&found);
    }
    signal("-KILL", &tree);
}

struct Bench {
    program: PathBuf,
    dir: tempfile::TempDir,
    user: String,
    host_key: PrivateKey,
}

impl Bench {
    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// Starts a server and logs in with the key in `key_file`.
    fn login(
        &self,
        name: &str,
        key_file: &str,
        change: impl FnOnce(&mut ConnectOptions),
    ) -> (Sshd, Connected) {
        let sshd = Sshd::start(&self.program, self.dir.path(), name);
        let known_hosts = self.path(&format!("{name}.known_hosts"));
        known_hosts::learn(
            &known_hosts,
            "127.0.0.1",
            sshd.port,
            self.host_key.public_key(),
        )
        .unwrap();

        let mut host = Host::new("real sshd", "127.0.0.1");
        host.port = sshd.port;
        host.user = self.user.clone();
        host.auth = AuthMethod::Key;
        host.key_path = self.path(key_file).display().to_string();
        let mut options = ConnectOptions {
            known_hosts: Some(known_hosts),
            ssh_dir: Some(self.path("no-default-keys")),
            use_agent: false,
            detect_os: false,
            timeout: Duration::from_secs(20),
            ..ConnectOptions::default()
        };
        change(&mut options);

        let mut connecting = connect(&host, options);
        let mut log = Vec::new();
        loop {
            match connecting
                .events
                .recv_timeout(WAIT)
                .expect("connecting stalled")
            {
                ConnectEvent::Stage(_) => {}
                ConnectEvent::Log(line) => log.push(line.text),
                ConnectEvent::Connected(connected) => return (sshd, *connected),
                ConnectEvent::Failed(error) => panic!(
                    "{name}: {error}\nclient log:\n{}\nsshd log:\n{}",
                    log.join("\n"),
                    sshd.log_text()
                ),
                other => panic!("{name}: unexpected question {other:?}"),
            }
        }
    }
}

fn read_until(events: &mut Events<ShellEvent>, needle: &str) -> String {
    let mut text = String::new();
    while !text.contains(needle) {
        match events.recv_timeout(WAIT) {
            Ok(ShellEvent::Output(bytes)) => text.push_str(&String::from_utf8_lossy(&bytes)),
            other => panic!("no {needle:?} from the shell: {other:?}, after {text:?}"),
        }
    }
    text
}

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

/// Prints the terminal width as `w=<cols>=`; the typed command itself
/// does not contain that text.
fn width_command() -> &'static str {
    if cfg!(windows) {
        "powershell -NoProfile -Command \"'w=' + [Console]::WindowWidth + '='\"\r"
    } else {
        "echo w=$(stty size | cut -d' ' -f2)=\n"
    }
}

#[test]
#[ignore = "needs BOXFISH_SSHD=<full path to sshd>"]
fn real_openssh_server() {
    let Some(program) = std::env::var_os("BOXFISH_SSHD").map(PathBuf::from) else {
        eprintln!("skipped: set BOXFISH_SSHD to the full path of sshd to run this test");
        return;
    };
    assert!(program.is_file(), "BOXFISH_SSHD does not point to a file");
    let user = std::env::var(if cfg!(windows) { "USERNAME" } else { "USER" }).unwrap();

    let dir = tempfile::Builder::new()
        .prefix("boxfish-real-sshd-")
        .tempdir()
        .unwrap();
    let bench = Bench {
        program,
        dir,
        user,
        host_key: new_key(Algorithm::Ed25519),
    };
    write_key(&bench.path("host_key"), &bench.host_key, None);

    let keys = [
        ("ed25519", new_key(Algorithm::Ed25519), None),
        (
            "rsa",
            new_key(Algorithm::Rsa {
                hash: Some(HashAlg::Sha256),
            }),
            None,
        ),
        (
            "ecdsa",
            new_key(Algorithm::Ecdsa {
                curve: EcdsaCurve::NistP256,
            }),
            None,
        ),
        ("encrypted", new_key(Algorithm::Ed25519), Some(PASSPHRASE)),
    ];
    let mut authorized = String::new();
    for (name, key, passphrase) in &keys {
        write_key(&bench.path(name), key, *passphrase);
        authorized.push_str(&key.public_key().to_openssh().unwrap());
        authorized.push('\n');
    }
    std::fs::write(bench.path("authorized_keys"), authorized).unwrap();

    // Each kind of key logs in and runs a command.
    for (name, _, passphrase) in &keys[1..] {
        let (_sshd, connected) = bench.login(name, name, |options| {
            options.passphrase = passphrase.map(Into::into);
        });
        let output = connected
            .session
            .exec(format!("echo key-{name}"), ExecOptions::default())
            .wait()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert_eq!(stdout.trim(), format!("key-{name}"));
        assert_eq!(output.exit_code, Some(0));
        connected.session.disconnect();
        eprintln!("login with the {name} key: ok");
    }

    // Everything else over one connection.
    let (mut sshd, connected) = bench.login("main", "ed25519", |options| {
        options.shell = Some(PtySize { cols: 97, rows: 30 });
    });
    let Connected { session, shell } = connected;
    eprintln!("login with the ed25519 key: ok");

    let mut shell = shell.expect("a shell was asked for");
    assert!(shell.handle.write(width_command()));
    read_until(&mut shell.events, "w=97=");
    shell.handle.resize(PtySize {
        cols: 123,
        rows: 40,
    });
    // The server learns the new size a moment after the request is sent.
    std::thread::sleep(Duration::from_millis(500));
    shell.handle.write(width_command());
    read_until(&mut shell.events, "w=123=");
    eprintln!("shell with resize: ok");

    let output = session
        .exec("exit 3", ExecOptions::default())
        .wait()
        .unwrap();
    assert_eq!(output.exit_code, Some(3));
    let output = session
        .exec("echo to-stderr 1>&2", ExecOptions::default())
        .wait()
        .unwrap();
    assert!(String::from_utf8_lossy(&output.stderr).contains("to-stderr"));
    assert!(output.stdout.is_empty());
    eprintln!("exec with exit code and stderr: ok");

    let sftp = session.sftp().wait().unwrap();
    let remote_dir = if cfg!(windows) {
        format!("/{}", slashes(bench.dir.path()))
    } else {
        slashes(bench.dir.path())
    };
    let remote = format!("{remote_dir}/remote.bin");
    let data: Vec<u8> = (0..3 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(bench.path("local.bin"), &data).unwrap();
    let sent = sftp.upload(bench.path("local.bin"), remote.as_str()).wait();
    assert_eq!(sent.unwrap(), data.len() as u64);
    assert!(std::fs::read(bench.path("remote.bin")).unwrap() == data);
    let got = sftp
        .download(remote.as_str(), bench.path("back.bin"))
        .wait();
    assert_eq!(got.unwrap(), data.len() as u64);
    assert!(std::fs::read(bench.path("back.bin")).unwrap() == data);

    let note = format!("{remote_dir}/note.txt");
    sftp.write_file(note.as_str(), b"first".to_vec())
        .wait()
        .unwrap();
    assert_eq!(std::fs::read(bench.path("note.txt")).unwrap(), b"first");
    // Over an existing file: either safely or with an honest refusal.
    match sftp.write_file(note.as_str(), b"second".to_vec()).wait() {
        Ok(()) => eprintln!("sftp: an existing file was replaced through a temporary one"),
        Err(SshError::WouldOverwriteInPlace(_)) => {
            eprintln!("sftp: safe replace is not possible here, writing in place");
            assert_eq!(std::fs::read(bench.path("note.txt")).unwrap(), b"first");
            sftp.write_file_in_place(note.as_str(), b"second".to_vec())
                .wait()
                .unwrap();
        }
        Err(error) => panic!("{error}"),
    }
    assert_eq!(
        sftp.read_file(note.as_str(), 1024).wait().unwrap(),
        b"second"
    );
    let moved = format!("{remote_dir}/moved.txt");
    sftp.rename(note.as_str(), moved.as_str()).wait().unwrap();
    let names: Vec<String> = sftp
        .list(remote_dir.as_str())
        .wait()
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert!(names.contains(&"moved.txt".to_string()) && !names.contains(&"note.txt".to_string()));
    assert!(
        names.iter().all(|name| !name.contains(".boxfish-")),
        "temporary files were left: {names:?}"
    );
    sftp.remove_file(moved.as_str()).wait().unwrap();
    assert!(!bench.path("moved.txt").exists());
    eprintln!("sftp there and back: ok");

    let tunnel = session
        .forward_local(ForwardSpec {
            local_port: 0,
            remote_host: "127.0.0.1".into(),
            remote_port: echo_server(),
        })
        .wait()
        .unwrap();
    let mut socket = std::net::TcpStream::connect(("127.0.0.1", tunnel.local_port())).unwrap();
    socket.set_read_timeout(Some(WAIT)).unwrap();
    socket.write_all(&data[..200_000]).unwrap();
    let mut reply = vec![0; 200_000];
    socket.read_exact(&mut reply).unwrap();
    assert!(reply == data[..200_000]);
    eprintln!("tunnel: ok");

    let mut events = session.subscribe();
    sshd.kill();
    let event = events.recv_timeout(WAIT).expect("the loss went unnoticed");
    let SessionEvent::Closed(Some(lost)) = event else {
        panic!("unexpected event: {event:?}");
    };
    assert!(matches!(lost, SshError::Disconnected(_)), "{lost:?}");
    assert!(!session.is_alive());
    let error = session
        .exec("echo late", ExecOptions::default())
        .wait()
        .unwrap_err();
    assert_eq!(error, lost);
    eprintln!("killed sshd is reported as a lost connection: ok ({lost})");
}
