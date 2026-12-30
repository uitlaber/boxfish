//! An SSH server inside the test process, on 127.0.0.1, with an in-memory
//! file system behind SFTP. Nothing here touches the real `~/.ssh`.

#![allow(dead_code)]

pub mod docker;
pub mod store;

use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::{Auth, ChannelOpenHandle, Msg, Response, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId, ChannelMsg, MethodKind, MethodSet, Pty};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Packet, SftpHandle, SftpString,
    Status, StatusCode, Version,
};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::net::Shutdown;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const USER: &str = "tester";
pub const HOME: &str = "/home/tester";
pub const CODE: &str = "123456";

pub fn new_key(algorithm: Algorithm) -> PrivateKey {
    PrivateKey::random(&mut russh::keys::key::safe_rng(), algorithm).unwrap()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Interactive {
    Off,
    Password,
    PasswordThenCode,
}

pub struct ServerOptions {
    pub host_keys: Vec<PrivateKey>,
    pub password: Option<String>,
    pub authorized: Vec<PublicKey>,
    pub interactive: Interactive,
    pub methods: Vec<MethodKind>,
    pub os_release: String,
    pub posix_rename: bool,
    pub append_on_open: bool,
    /// Report symlinks in listings as whatever they point to.
    pub listing_follows_links: bool,
    /// The command `sh` runs a real shell of this computer with this home,
    /// and the keys in its `authorized_keys` let in. Without it there is no
    /// `sh`, as on a server with no POSIX shell.
    pub sh_home: Option<std::path::PathBuf>,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            host_keys: vec![new_key(Algorithm::Ed25519)],
            password: Some("correct horse".into()),
            authorized: Vec::new(),
            interactive: Interactive::Off,
            methods: vec![MethodKind::Password, MethodKind::PublicKey],
            os_release: "PRETTY_NAME=\"Ubuntu 24.04 LTS\"\nID=ubuntu\n".into(),
            posix_rename: true,
            append_on_open: false,
            listing_follows_links: false,
            sh_home: None,
        }
    }
}

pub struct State {
    pub options: ServerOptions,
    pub fs: Mutex<MemFs>,
    /// TCP connections accepted so far.
    pub accepted: AtomicUsize,
    /// Commands run outside a shell.
    pub execs: AtomicUsize,
    /// Signals sent to commands.
    pub signals: Mutex<Vec<String>>,
    /// Bytes the shell `flood` command managed to send.
    pub flood_sent: AtomicU64,
    /// Shells started with marks around their commands.
    pub marked_shells: AtomicUsize,
    /// How the last of them was started.
    pub marked_command: Mutex<String>,
    /// Hang up on everybody who comes, like a server that is starting.
    pub away: std::sync::atomic::AtomicBool,
    /// Every line the shells received.
    pub shell_lines: Mutex<Vec<String>>,
    /// SFTP bytes that may still be written before the server cuts the line.
    pub write_budget: Mutex<Option<u64>>,
    /// Refuse to create new files over SFTP, like a folder without write access.
    pub deny_create: std::sync::atomic::AtomicBool,
    /// Refuse every rename over SFTP without saying why.
    pub deny_rename: std::sync::atomic::AtomicBool,
    /// What the look at processor, memory and disks prints.
    pub stats: Mutex<String>,
    /// How many times the whole server was looked at.
    pub looks: AtomicUsize,
    pub docker: Mutex<docker::Docker>,
    sockets: Mutex<Vec<std::net::TcpStream>>,
}

impl State {
    /// Cuts only the connection accepted last.
    #[allow(dead_code)]
    pub fn kill_last_connection(&self) {
        if let Some(socket) = self.sockets.lock().unwrap().pop() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    /// Cuts every connection without a goodbye, like a dead network.
    pub fn kill_connections(&self) {
        for socket in self.sockets.lock().unwrap().drain(..) {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

pub struct TestServer {
    pub port: u16,
    pub state: Arc<State>,
    _runtime: tokio::runtime::Runtime,
}

impl TestServer {
    pub fn start(options: ServerOptions) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let mut config = russh::server::Config::default();
        config.keys = options.host_keys.clone();
        config.methods = MethodSet::from(options.methods.as_slice());
        config.auth_rejection_time = Duration::ZERO;
        config.auth_rejection_time_initial = Some(Duration::ZERO);
        config.inactivity_timeout = None;
        let config = Arc::new(config);
        let state = Arc::new(State {
            options,
            fs: Mutex::new(MemFs::new()),
            accepted: AtomicUsize::new(0),
            execs: AtomicUsize::new(0),
            signals: Mutex::default(),
            flood_sent: AtomicU64::new(0),
            marked_shells: AtomicUsize::new(0),
            marked_command: Mutex::new(String::new()),
            away: std::sync::atomic::AtomicBool::new(false),
            shell_lines: Mutex::new(Vec::new()),
            write_budget: Mutex::new(None),
            deny_create: std::sync::atomic::AtomicBool::new(false),
            deny_rename: std::sync::atomic::AtomicBool::new(false),
            stats: Mutex::new(String::new()),
            looks: AtomicUsize::new(0),
            docker: Mutex::default(),
            sockets: Mutex::new(Vec::new()),
        });

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = state.clone();
        runtime.spawn(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            while let Ok((socket, _)) = listener.accept().await {
                shared.accepted.fetch_add(1, Ordering::SeqCst);
                if shared.away.load(Ordering::SeqCst) {
                    continue;
                }
                let socket = socket.into_std().unwrap();
                shared
                    .sockets
                    .lock()
                    .unwrap()
                    .push(socket.try_clone().unwrap());
                let socket = tokio::net::TcpStream::from_std(socket).unwrap();
                let connection = Connection {
                    state: shared.clone(),
                    channels: HashMap::new(),
                    sizes: Arc::new(Mutex::new(HashMap::new())),
                    interactive_step: 0,
                };
                let config = config.clone();
                tokio::spawn(async move {
                    if let Ok(session) = russh::server::run_stream(config, socket, connection).await
                    {
                        let _ = session.await;
                    }
                });
            }
        });
        Self {
            port,
            state,
            _runtime: runtime,
        }
    }
}

type Sizes = Arc<Mutex<HashMap<ChannelId, (u32, u32)>>>;

struct Connection {
    state: Arc<State>,
    channels: HashMap<ChannelId, Channel<Msg>>,
    sizes: Sizes,
    interactive_step: u8,
}

fn prompt(text: &'static str, echo: bool) -> Auth {
    Auth::Partial {
        name: Cow::Borrowed(""),
        instructions: Cow::Borrowed(""),
        prompts: Cow::Owned(vec![(Cow::Borrowed(text), echo)]),
    }
}

impl russh::server::Handler for Connection {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        let right = user == USER && self.state.options.password.as_deref() == Some(password);
        Ok(if right { Auth::Accept } else { Auth::reject() })
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        let known = self
            .state
            .options
            .authorized
            .iter()
            .any(|allowed| allowed.key_data() == key.public_key.key_data());
        let installed = self
            .state
            .options
            .sh_home
            .as_ref()
            .and_then(|home| std::fs::read_to_string(home.join(".ssh/authorized_keys")).ok());
        let known = known
            || installed.iter().flat_map(|text| text.lines()).any(|line| {
                russh::keys::PublicKey::from_openssh(line)
                    .is_ok_and(|allowed| allowed.key_data() == key.public_key.key_data())
            });
        Ok(if user == USER && known {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        user: &str,
        _submethods: &str,
        response: Option<Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        let mode = self.state.options.interactive;
        let Some(response) = response else {
            self.interactive_step = 1;
            return Ok(prompt("Password: ", false));
        };
        let answers: Vec<String> = response
            .map(|answer| String::from_utf8_lossy(&answer).into_owned())
            .collect();
        let answer = answers.first().cloned().unwrap_or_default();
        let step = std::mem::replace(&mut self.interactive_step, 0);
        let password = self.state.options.password.clone().unwrap_or_default();
        Ok(match (step, mode) {
            (1, Interactive::Password) if user == USER && answer == password => Auth::Accept,
            (1, Interactive::PasswordThenCode) if user == USER && answer == password => {
                self.interactive_step = 2;
                prompt("Verification code: ", true)
            }
            (2, Interactive::PasswordThenCode) if answer == CODE => Auth::Accept,
            _ => Auth::reject(),
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        match tokio::net::TcpStream::connect((host_to_connect, port_to_connect as u16)).await {
            Ok(mut target) => {
                reply.accept().await;
                tokio::spawn(async move {
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut target).await;
                });
            }
            Err(_) => reply.reject(russh::ChannelOpenFailure::ConnectFailed).await,
        }
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.sizes
            .lock()
            .unwrap()
            .insert(channel, (col_width, row_height));
        session.channel_success(channel)
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.sizes
            .lock()
            .unwrap()
            .insert(channel, (col_width, row_height));
        Ok(())
    }

    async fn shell_request(
        &mut self,
        id: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let Some(channel) = self.channels.remove(&id) else {
            return session.channel_failure(id);
        };
        session.channel_success(id)?;
        tokio::spawn(shell(channel, self.sizes.clone(), self.state.clone()));
        Ok(())
    }

    async fn exec_request(
        &mut self,
        id: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let Some(channel) = self.channels.remove(&id) else {
            return session.channel_failure(id);
        };
        session.channel_success(id)?;
        let command = String::from_utf8_lossy(data).into_owned();
        if !command.contains("BOXFISH_INIT") {
            self.state.execs.fetch_add(1, Ordering::SeqCst);
        }
        // The login shell that marks its commands.
        if command.contains("BOXFISH_INIT") {
            self.state.marked_shells.fetch_add(1, Ordering::SeqCst);
            *self.state.marked_command.lock().unwrap() = command;
            tokio::spawn(shell(channel, self.sizes.clone(), self.state.clone()));
            return Ok(());
        }
        tokio::spawn(exec(channel, command, self.state.clone()));
        Ok(())
    }

    async fn signal(
        &mut self,
        _: ChannelId,
        signal: russh::Sig,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        let mut signals = self.state.signals.lock().unwrap();
        signals.push(format!("{signal:?}"));
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        match self.channels.remove(&id) {
            Some(channel) if name == "sftp" => {
                session.channel_success(id)?;
                let sftp = SftpServer {
                    state: self.state.clone(),
                    handles: HashMap::new(),
                    next: 0,
                };
                russh_sftp::server::run(channel.into_stream(), sftp).await;
                Ok(())
            }
            _ => session.channel_failure(id),
        }
    }
}

/// The byte at `offset` of the endless stream the `flood` and `big` commands send.
pub fn pattern(offset: u64) -> u8 {
    (offset % 251) as u8
}

async fn send_pattern(channel: &Channel<Msg>, total: u64, sent: Option<&AtomicU64>) -> bool {
    let mut offset = 0;
    while offset < total {
        let len = (total - offset).min(32 * 1024);
        let chunk: Vec<u8> = (offset..offset + len).map(pattern).collect();
        if channel.data_bytes(chunk).await.is_err() {
            return false;
        }
        offset += len;
        if let Some(sent) = sent {
            sent.store(offset, Ordering::SeqCst);
        }
    }
    true
}

/// A line-based toy shell: `size`, `exit N`, `flood N`, anything else is echoed.
async fn shell(mut channel: Channel<Msg>, sizes: Sizes, state: Arc<State>) {
    let _ = channel.data_bytes(&b"ready\n"[..]).await;
    let mut line = Vec::new();
    while let Some(message) = channel.wait().await {
        let ChannelMsg::Data { data } = message else {
            continue;
        };
        for byte in data.iter().copied() {
            if byte != b'\n' {
                line.push(byte);
                continue;
            }
            let text = String::from_utf8_lossy(&std::mem::take(&mut line)).into_owned();
            state.shell_lines.lock().unwrap().push(text.clone());
            let mut words = text.split_whitespace();
            match (words.next(), words.next()) {
                (Some("size"), _) => {
                    let (cols, rows) = sizes
                        .lock()
                        .unwrap()
                        .get(&channel.id())
                        .copied()
                        .unwrap_or_default();
                    let _ = channel
                        .data_bytes(format!("size {cols}x{rows}\n").into_bytes())
                        .await;
                }
                (Some("exit"), Some(code)) => {
                    let _ = channel.exit_status(code.parse().unwrap_or(1)).await;
                    let _ = channel.eof().await;
                    let _ = channel.close().await;
                    return;
                }
                (Some("flood"), Some(total)) => {
                    let total = total.parse().unwrap_or(0);
                    if !send_pattern(&channel, total, Some(&state.flood_sent)).await {
                        return;
                    }
                }
                _ => {
                    let _ = channel.data_bytes(format!("{text}\n").into_bytes()).await;
                }
            }
        }
    }
}

/// A POSIX shell of this computer; Git brings one to Windows.
pub fn local_sh() -> Option<std::path::PathBuf> {
    let places: &[&str] = match cfg!(windows) {
        true => &[
            "C:/Program Files/Git/usr/bin/sh.exe",
            "C:/Program Files (x86)/Git/usr/bin/sh.exe",
        ],
        false => &["/bin/sh"],
    };
    places
        .iter()
        .map(Into::into)
        .find(|sh: &std::path::PathBuf| sh.is_file())
}

/// Runs the script that comes as the input of `sh`, with the made-up home.
async fn shell_script(mut channel: Channel<Msg>, state: &State) {
    let mut script = Vec::new();
    while let Some(message) = channel.wait().await {
        match message {
            ChannelMsg::Data { data } => script.extend_from_slice(&data),
            ChannelMsg::Eof => break,
            _ => {}
        }
    }
    let home = state.options.sh_home.clone().expect("a home for the shell");
    let sh = local_sh().expect("a shell on this computer");
    let tools = sh.parent().expect("the folder of the shell").to_path_buf();
    let output = tokio::task::spawn_blocking(move || {
        use std::io::Write as _;
        use std::process::{Command, Stdio};
        let path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(std::iter::once(tools).chain(std::env::split_paths(&path)))
            .expect("a PATH");
        let mut child = Command::new(sh)
            .env("HOME", home.display().to_string().replace('\\', "/"))
            .env("PATH", path)
            .current_dir(&home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("sh did not start");
        child
            .stdin
            .take()
            .expect("an input")
            .write_all(&script)
            .expect("the script was not read");
        child.wait_with_output().expect("sh did not end")
    })
    .await
    .expect("the shell thread");
    let _ = channel.data_bytes(output.stdout).await;
    let _ = channel.extended_data_bytes(1, output.stderr).await;
    let code = output.status.code().unwrap_or(1);
    let _ = channel.exit_status(code as u32).await;
    let _ = channel.eof().await;
    let _ = channel.close().await;
}

async fn exec(channel: Channel<Msg>, command: String, state: Arc<State>) {
    if command.starts_with("docker ") || command.starts_with("sh -c 'docker ") {
        return docker::run(channel, command, &state.docker).await;
    }
    // The look at the whole server: fixed parts around what `stats` holds.
    if command.contains("BOXFISH_KERNEL") {
        let stats = state.stats.lock().unwrap().clone();
        let answer = format!(
            "{}\nBOXFISH_KERNEL\nLinux 6.8.0\nBOXFISH_UPTIME\n93784.11 1.0\nBOXFISH_LOAD\n\
             0.10 0.20 0.30 1/200 7\nBOXFISH_CORES\n4\nBOXFISH_SWAP\nSwapTotal: 1000 kB\n\
             SwapFree: 900 kB\nBOXFISH_STATS\n{stats}",
            state.options.os_release
        );
        state.looks.fetch_add(1, Ordering::SeqCst);
        let _ = channel.data_bytes(answer.into_bytes()).await;
        let _ = channel.exit_status(0).await;
        let _ = channel.eof().await;
        let _ = channel.close().await;
        return;
    }
    if command == "sh" && state.options.sh_home.is_some() {
        return shell_script(channel, &state).await;
    }
    let mut words = command.split_whitespace();
    let code = match (words.next(), words.next()) {
        (Some("echo-both"), _) => {
            let _ = channel.data_bytes(&b"out"[..]).await;
            let _ = channel.extended_data_bytes(1, &b"err"[..]).await;
            3
        }
        (Some("big"), Some(total)) => {
            if !send_pattern(&channel, total.parse().unwrap_or(0), None).await {
                return;
            }
            0
        }
        (Some("sleep"), _) => {
            tokio::time::sleep(Duration::from_secs(120)).await;
            0
        }
        (Some("head"), Some("-n")) if command.contains("/proc/stat") => {
            let stats = state.stats.lock().unwrap().clone();
            let _ = channel.data_bytes(stats.into_bytes()).await;
            0
        }
        (Some("getent"), Some("passwd")) => {
            let line = &b"deploy:x:1000:1000::/home/deploy:/bin/sh\n"[..];
            let _ = channel.data_bytes(line).await;
            0
        }
        (Some("cat"), Some("/etc/os-release")) => {
            let _ = channel
                .data_bytes(state.options.os_release.clone().into_bytes())
                .await;
            0
        }
        _ => {
            let _ = channel
                .extended_data_bytes(1, &b"unknown command"[..])
                .await;
            127
        }
    };
    let _ = channel.exit_status(code).await;
    let _ = channel.eof().await;
    let _ = channel.close().await;
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Kind {
    Dir,
    File(Vec<u8>),
    Link(String),
}

#[derive(Clone, Debug)]
pub struct Node {
    pub kind: Kind,
    pub mode: u32,
    /// New files belong to user 1000, who cannot give them away.
    pub uid: u32,
}

/// Absolute `/`-separated paths mapped to nodes. `/` itself is implied.
pub struct MemFs {
    pub nodes: BTreeMap<String, Node>,
    /// When a path was modified, where it matters.
    pub times: BTreeMap<String, u32>,
}

fn normalize(path: &str) -> String {
    let joined = match path.starts_with('/') {
        true => path.to_string(),
        false => format!("{HOME}/{path}"),
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) | None => "/",
        Some(at) => &path[..at],
    }
}

fn leaf(path: &str) -> &str {
    &path[path.rfind('/').map_or(0, |at| at + 1)..]
}

impl MemFs {
    fn new() -> Self {
        let mut fs = Self {
            nodes: BTreeMap::new(),
            times: BTreeMap::new(),
        };
        fs.add_dir("/home");
        fs.add_dir(HOME);
        fs
    }

    pub fn add_dir(&mut self, path: &str) {
        self.nodes.insert(
            path.into(),
            Node {
                kind: Kind::Dir,
                mode: 0o755,
                uid: 1000,
            },
        );
    }

    pub fn add_file(&mut self, path: &str, data: &[u8]) {
        let kind = Kind::File(data.to_vec());
        self.nodes.insert(
            path.into(),
            Node {
                kind,
                mode: 0o644,
                uid: 1000,
            },
        );
    }

    pub fn add_link(&mut self, path: &str, target: &str) {
        let kind = Kind::Link(target.into());
        self.nodes.insert(
            path.into(),
            Node {
                kind,
                mode: 0o777,
                uid: 1000,
            },
        );
    }

    pub fn file(&self, path: &str) -> Option<&[u8]> {
        match &self.nodes.get(path)?.kind {
            Kind::File(data) => Some(data),
            _ => None,
        }
    }

    pub fn exists(&self, path: &str) -> bool {
        path == "/" || self.nodes.contains_key(path)
    }

    pub fn paths(&self) -> Vec<String> {
        self.nodes.keys().cloned().collect()
    }

    fn is_dir(&self, path: &str) -> bool {
        path == "/"
            || matches!(
                self.nodes.get(path),
                Some(Node {
                    kind: Kind::Dir,
                    ..
                })
            )
    }

    /// Resolves symlinks in every component but, unless `follow_last`, the last.
    fn resolve(&self, path: &str, follow_last: bool) -> String {
        let mut path = normalize(path);
        for _ in 0..16 {
            let mut prefix = String::new();
            let mut changed = false;
            let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
            for (at, part) in parts.iter().enumerate() {
                let dir = prefix.clone();
                prefix = format!("{prefix}/{part}");
                let last = at + 1 == parts.len();
                if let Some(Node {
                    kind: Kind::Link(target),
                    ..
                }) = self.nodes.get(&prefix)
                {
                    if last && !follow_last {
                        break;
                    }
                    let base = match target.starts_with('/') {
                        true => target.clone(),
                        false => format!("{dir}/{target}"),
                    };
                    let rest = parts[at + 1..].join("/");
                    path = normalize(&format!("{base}/{rest}"));
                    changed = true;
                    break;
                }
            }
            if !changed {
                break;
            }
        }
        path
    }

    fn children(&self, dir: &str) -> Vec<String> {
        let prefix = match dir {
            "/" => "/".to_string(),
            dir => format!("{dir}/"),
        };
        self.nodes
            .keys()
            .filter(|path| path.starts_with(&prefix) && !path[prefix.len()..].contains('/'))
            .cloned()
            .collect()
    }

    fn attrs(&self, path: &str) -> Option<FileAttributes> {
        let root = Node {
            kind: Kind::Dir,
            mode: 0o755,
            uid: 1000,
        };
        let node = if path == "/" {
            &root
        } else {
            self.nodes.get(path)?
        };
        let (kind, size) = match &node.kind {
            Kind::Dir => (0o040000, 0),
            Kind::File(data) => (0o100000, data.len() as u64),
            Kind::Link(target) => (0o120000, target.len() as u64),
        };
        Some(FileAttributes {
            size: Some(size),
            uid: Some(node.uid),
            gid: Some(1000),
            permissions: Some(kind | node.mode),
            atime: Some(1_700_000_000),
            mtime: Some(self.times.get(path).copied().unwrap_or(1_700_000_000)),
            ..FileAttributes::empty()
        })
    }

    /// Moves a node and, for a folder, everything inside it.
    fn rename(&mut self, from: &str, to: &str) {
        let inside = format!("{from}/");
        let moved: Vec<String> = self
            .nodes
            .keys()
            .filter(|path| *path == from || path.starts_with(&inside))
            .cloned()
            .collect();
        for path in moved {
            let node = self.nodes.remove(&path).unwrap();
            self.nodes
                .insert(format!("{to}{}", &path[from.len()..]), node);
        }
    }
}

enum Open {
    File(String),
    Dir(Option<Vec<File>>),
}

struct SftpServer {
    state: Arc<State>,
    handles: HashMap<SftpHandle, Open>,
    next: u32,
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en-US".into(),
    }
}

/// Reads the next length-prefixed string of an extended request.
fn take_string(data: &mut &[u8]) -> Option<String> {
    let len = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
    let text = String::from_utf8(data.get(4..4 + len)?.to_vec()).ok()?;
    *data = &data[4 + len..];
    Some(text)
}

impl SftpServer {
    fn new_handle(&mut self, open: Open) -> SftpHandle {
        self.next += 1;
        let handle = SftpHandle::from(format!("h{}", self.next));
        self.handles.insert(handle.clone(), open);
        handle
    }

    fn file_path(&self, handle: &SftpHandle) -> Result<String, StatusCode> {
        match self.handles.get(handle) {
            Some(Open::File(path)) => Ok(path.clone()),
            _ => Err(StatusCode::Failure),
        }
    }
}

impl russh_sftp::server::Handler for SftpServer {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        let mut version = Version::new();
        if self.state.options.posix_rename {
            version
                .extensions
                .insert("posix-rename@openssh.com".into(), "1".into());
        }
        Ok(version)
    }

    async fn open(
        &mut self,
        id: u32,
        filename: SftpString,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let mut fs = self.state.fs.lock().unwrap();
        let path = fs.resolve(&filename.to_string(), true);
        let can_create = pflags.contains(OpenFlags::CREATE) && fs.is_dir(parent(&path));
        match fs.nodes.get_mut(&path) {
            Some(_) if pflags.contains(OpenFlags::CREATE | OpenFlags::EXCLUDE) => {
                return Err(StatusCode::Failure);
            }
            Some(Node {
                kind: Kind::File(data),
                ..
            }) => {
                if self.state.options.append_on_open && pflags.contains(OpenFlags::READ) {
                    data.extend_from_slice(b" plus");
                }
                if pflags.contains(OpenFlags::TRUNCATE) {
                    data.clear();
                }
            }
            Some(_) => return Err(StatusCode::Failure),
            None if can_create && self.state.deny_create.load(Ordering::SeqCst) => {
                return Err(StatusCode::PermissionDenied);
            }
            None if can_create => fs.add_file(&path, b""),
            None => return Err(StatusCode::NoSuchFile),
        }
        drop(fs);
        Ok(Handle {
            id,
            handle: self.new_handle(Open::File(path)),
        })
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Result<Status, Self::Error> {
        self.handles.remove(&handle);
        Ok(ok(id))
    }

    async fn read(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let path = self.file_path(&handle)?;
        let fs = self.state.fs.lock().unwrap();
        let data = fs.file(&path).ok_or(StatusCode::NoSuchFile)?;
        let start = offset as usize;
        if start >= data.len() {
            return Err(StatusCode::Eof);
        }
        let end = data.len().min(start + len as usize);
        Ok(Data {
            id,
            data: data[start..end].to_vec(),
        })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let path = self.file_path(&handle)?;
        if let Some(budget) = self.state.write_budget.lock().unwrap().as_mut() {
            *budget = budget.saturating_sub(data.len() as u64);
            if *budget == 0 {
                self.state.kill_connections();
                return Err(StatusCode::Failure);
            }
        }
        let mut fs = self.state.fs.lock().unwrap();
        let Some(Node {
            kind: Kind::File(file),
            ..
        }) = fs.nodes.get_mut(&path)
        else {
            return Err(StatusCode::NoSuchFile);
        };
        let end = offset as usize + data.len();
        if file.len() < end {
            file.resize(end, 0);
        }
        file[offset as usize..end].copy_from_slice(&data);
        Ok(ok(id))
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let fs = self.state.fs.lock().unwrap();
        let attrs = fs.attrs(&fs.resolve(&path.to_string(), false));
        Ok(Attrs {
            id,
            attrs: attrs.ok_or(StatusCode::NoSuchFile)?,
        })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, Self::Error> {
        let fs = self.state.fs.lock().unwrap();
        let attrs = fs.attrs(&fs.resolve(&path.to_string(), true));
        Ok(Attrs {
            id,
            attrs: attrs.ok_or(StatusCode::NoSuchFile)?,
        })
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Result<Attrs, Self::Error> {
        let path = self.file_path(&handle)?;
        let attrs = self.state.fs.lock().unwrap().attrs(&path);
        Ok(Attrs {
            id,
            attrs: attrs.ok_or(StatusCode::NoSuchFile)?,
        })
    }

    async fn setstat(
        &mut self,
        id: u32,
        path: SftpString,
        attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let mut fs = self.state.fs.lock().unwrap();
        let path = fs.resolve(&path.to_string(), true);
        let node = fs.nodes.get_mut(&path).ok_or(StatusCode::NoSuchFile)?;
        if attrs.uid.is_some_and(|uid| uid != node.uid) {
            return Err(StatusCode::PermissionDenied);
        }
        if let Some(mode) = attrs.permissions {
            node.mode = mode & 0o7777;
        }
        Ok(ok(id))
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Result<Handle, Self::Error> {
        let fs = self.state.fs.lock().unwrap();
        let dir = fs.resolve(&path.to_string(), true);
        if !fs.is_dir(&dir) {
            return Err(StatusCode::NoSuchFile);
        }
        let follow = self.state.options.listing_follows_links;
        let files = fs
            .children(&dir)
            .into_iter()
            .filter_map(|child| {
                let shown = if follow {
                    fs.resolve(&child, true)
                } else {
                    child.clone()
                };
                let attrs = fs.attrs(&shown).or_else(|| fs.attrs(&child))?;
                Some(File::new(leaf(&child), attrs))
            })
            .collect();
        drop(fs);
        Ok(Handle {
            id,
            handle: self.new_handle(Open::Dir(Some(files))),
        })
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Result<Name, Self::Error> {
        match self.handles.get_mut(&handle) {
            Some(Open::Dir(files)) => match files.take() {
                Some(files) if !files.is_empty() => Ok(Name { id, files }),
                _ => Err(StatusCode::Eof),
            },
            _ => Err(StatusCode::Failure),
        }
    }

    async fn remove(&mut self, id: u32, filename: SftpString) -> Result<Status, Self::Error> {
        let mut fs = self.state.fs.lock().unwrap();
        let path = fs.resolve(&filename.to_string(), false);
        match fs.nodes.get(&path) {
            None => Err(StatusCode::NoSuchFile),
            Some(Node {
                kind: Kind::Dir, ..
            }) => Err(StatusCode::Failure),
            Some(_) => {
                fs.nodes.remove(&path);
                Ok(ok(id))
            }
        }
    }

    async fn mkdir(
        &mut self,
        id: u32,
        path: SftpString,
        _attrs: FileAttributes,
    ) -> Result<Status, Self::Error> {
        let mut fs = self.state.fs.lock().unwrap();
        let path = fs.resolve(&path.to_string(), false);
        if fs.exists(&path) || !fs.is_dir(parent(&path)) {
            return Err(StatusCode::Failure);
        }
        fs.add_dir(&path);
        Ok(ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Result<Status, Self::Error> {
        let mut fs = self.state.fs.lock().unwrap();
        let path = fs.resolve(&path.to_string(), false);
        if !fs.is_dir(&path) {
            return Err(StatusCode::NoSuchFile);
        }
        if !fs.children(&path).is_empty() {
            return Err(StatusCode::Failure);
        }
        fs.nodes.remove(&path);
        Ok(ok(id))
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        let fs = self.state.fs.lock().unwrap();
        let path = fs.resolve(&path.to_string(), true);
        Ok(Name {
            id,
            files: vec![File::dummy(path)],
        })
    }

    async fn rename(
        &mut self,
        id: u32,
        oldpath: SftpString,
        newpath: SftpString,
    ) -> Result<Status, Self::Error> {
        let mut fs = self.state.fs.lock().unwrap();
        let from = fs.resolve(&oldpath.to_string(), false);
        let to = fs.resolve(&newpath.to_string(), false);
        if !fs.exists(&from) {
            return Err(StatusCode::NoSuchFile);
        }
        if fs.exists(&to) || self.state.deny_rename.load(Ordering::SeqCst) {
            return Err(StatusCode::Failure);
        }
        fs.rename(&from, &to);
        Ok(ok(id))
    }

    async fn readlink(&mut self, id: u32, path: SftpString) -> Result<Name, Self::Error> {
        let fs = self.state.fs.lock().unwrap();
        let path = fs.resolve(&path.to_string(), false);
        match fs.nodes.get(&path) {
            Some(Node {
                kind: Kind::Link(target),
                ..
            }) => Ok(Name {
                id,
                files: vec![File::dummy(target.as_str())],
            }),
            _ => Err(StatusCode::NoSuchFile),
        }
    }

    async fn extended(
        &mut self,
        id: u32,
        request: String,
        data: Vec<u8>,
    ) -> Result<Packet, Self::Error> {
        if request != "posix-rename@openssh.com" || !self.state.options.posix_rename {
            return Err(StatusCode::OpUnsupported);
        }
        let mut data = data.as_slice();
        let from = take_string(&mut data).ok_or(StatusCode::BadMessage)?;
        let to = take_string(&mut data).ok_or(StatusCode::BadMessage)?;
        let mut fs = self.state.fs.lock().unwrap();
        let (from, to) = (fs.resolve(&from, false), fs.resolve(&to, false));
        if !fs.exists(&from) {
            return Err(StatusCode::NoSuchFile);
        }
        fs.nodes.remove(&to);
        fs.rename(&from, &to);
        Ok(Packet::Status(ok(id)))
    }
}
