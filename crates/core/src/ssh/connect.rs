//! Connecting to a host: network, server key, login, terminal.

use super::known_hosts::{self, HostKeyStatus};
use super::session::{self, Handle, Life, PtySize, Session, Shell};
use super::{Events, SecretText, SshError, runtime};
use crate::kept::{self, Decoded, KeptKey, KeptKeys, KeyError};
use crate::model::{AuthMethod, Host};
use crate::secrets::{self, Secret, Store};
use crate::text::{error_text, io_text};
use russh::client::{self, AuthResult, KeyboardInteractiveAuthResponse};
use russh::keys::agent::client::AgentClient;
use russh::keys::{self, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{MethodKind, MethodSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{OnceCell, mpsc, watch};
use zeroize::Zeroizing;

/// A store that takes longer to answer probably asks the person.
const STORE_NOTICE: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub struct ConnectOptions {
    /// A known password. Without it `saved` is looked into, and then the user
    /// is asked by an event.
    pub password: Option<SecretText>,
    /// The same for the key passphrase.
    pub passphrase: Option<SecretText>,
    /// Where the secrets of this host and of those on the way are kept.
    pub saved: Option<Saved>,
    /// `None` means `~/.ssh/known_hosts`.
    pub known_hosts: Option<PathBuf>,
    /// Where the default keys live. `None` means `~/.ssh`.
    pub ssh_dir: Option<PathBuf>,
    /// Try the system SSH agent when the host has no key file set.
    pub use_agent: bool,
    /// Where the agent listens: a named pipe on Windows, a socket path
    /// elsewhere. `None` means the system agent.
    pub agent_path: Option<String>,
    /// Limit for each network step. Time spent waiting for the user is free.
    pub timeout: Duration,
    pub keepalive: Option<Duration>,
    /// Open an interactive shell as the last step of connecting.
    pub shell: Option<PtySize>,
    /// Where that shell starts, for hosts with marked commands.
    pub folder: Option<String>,
    /// Recognise the server's system in the background after login.
    pub detect_os: bool,
    /// The hosts on the way, the first to connect to first; see [`route`].
    pub via: Vec<Jump>,
    /// The keys Boxfish keeps, for hosts that point at one.
    pub keys: Option<KeptKeys>,
}

/// The store of saved secrets. It is asked only for what signing in needs, so
/// a host that needs none never waits for it.
#[derive(Clone)]
pub struct Saved {
    pub store: Arc<dyn Store>,
    /// The host whose saved secrets did not fit the last time.
    pub skip: Option<String>,
    /// How long the store may take, asking the person. After that, and when it
    /// refuses, connecting fails. `None` is for a person at the window: they
    /// may take their time, and are asked for a secret that is refused.
    pub patience: Option<Duration>,
}

impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Saved")
    }
}

/// A host on the way to another one, with its own known secrets.
#[derive(Debug, Clone)]
pub struct Jump {
    pub host: Host,
    pub password: Option<SecretText>,
    pub passphrase: Option<SecretText>,
}

/// The hosts to go through to reach `host`, the first to connect to first.
/// Empty when it is reached directly, and when a host on the way is gone or
/// the way is a circle: [`connect`] then refuses instead of going directly.
pub fn route(host: &Host, hosts: &[Host]) -> Vec<Host> {
    let mut way: Vec<Host> = Vec::new();
    let mut next = host.via.as_ref();
    while let Some(id) = next {
        let known = hosts.iter().find(|other| other.id == *id);
        let Some(jump) = known.filter(|_| *id != host.id && way.iter().all(|h| h.id != *id)) else {
            return Vec::new();
        };
        next = jump.via.as_ref();
        way.push(jump.clone());
    }
    way.reverse();
    way
}

/// Whether the jumps are the whole way to the host.
fn leads_to(via: &[Jump], host: &Host) -> bool {
    let mut before = None;
    for host in via.iter().map(|jump| &jump.host).chain([host]) {
        if host.via.as_ref() != before {
            return false;
        }
        before = Some(&host.id);
    }
    true
}

/// The host on the way that a question is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpHost {
    pub id: String,
    pub name: String,
    pub user: String,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            password: None,
            passphrase: None,
            saved: None,
            known_hosts: None,
            ssh_dir: None,
            use_agent: true,
            agent_path: None,
            timeout: Duration::from_secs(15),
            keepalive: Some(Duration::from_secs(30)),
            shell: None,
            folder: None,
            detect_os: true,
            via: Vec::new(),
            keys: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Network,
    HostKey,
    Auth,
    Terminal,
}

/// A line for the connection log. Never contains secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    /// Unix time in milliseconds.
    pub time_ms: u64,
    pub text: String,
    pub error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyKind {
    /// Nothing is recorded for this server.
    New,
    /// Keys of other algorithms are recorded, so this one cannot be compared
    /// with them. More suspicious than a new server.
    OtherAlgorithm { known: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeyPrompt {
    pub host: String,
    pub port: u16,
    /// For example `ssh-ed25519`.
    pub algorithm: String,
    /// `SHA256:...`, as printed by `ssh-keygen -l`.
    pub fingerprint: String,
    pub kind: HostKeyKind,
    pub known_hosts: PathBuf,
    /// `None` when it is the host itself.
    pub jump: Option<JumpHost>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretKind {
    Password,
    /// `key_path` names the file, or the kept key; `key_id` is set for a kept
    /// key, and a password to be saved belongs under it, not under the host.
    Passphrase {
        key_path: String,
        key_id: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretPrompt {
    pub kind: SecretKind,
    /// The previous answer was wrong.
    pub retry: bool,
    /// `None` when it is the host itself.
    pub jump: Option<JumpHost>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptLine {
    pub text: String,
    /// `false` means the answer must be hidden while typed.
    pub echo: bool,
}

/// Questions from the server (keyboard-interactive), such as a 2FA code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthPrompt {
    pub name: String,
    pub instructions: String,
    pub prompts: Vec<PromptLine>,
    /// `None` when it is the host itself.
    pub jump: Option<JumpHost>,
}

#[derive(Debug)]
pub struct Connected {
    pub session: Session,
    /// Present when [`ConnectOptions::shell`] was set.
    pub shell: Option<Shell>,
}

impl std::fmt::Debug for Shell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Shell")
    }
}

#[derive(Debug)]
pub enum ConnectEvent {
    Stage(Stage),
    Log(LogLine),
    /// `true`: the store of secrets takes long, so it probably asks the person.
    /// `false`: it has answered.
    StoreAsks(bool),
    /// Waits for [`ConnectControl::trust_host_key`].
    HostKey(HostKeyPrompt),
    /// Waits for [`ConnectControl::send_secret`].
    Secret(SecretPrompt),
    /// Waits for [`ConnectControl::answer_prompt`].
    Prompt(AuthPrompt),
    /// Last event on success.
    Connected(Box<Connected>),
    /// Last event on failure.
    Failed(SshError),
}

enum Reply {
    HostKey(bool),
    Secret(Option<SecretText>),
    Prompt(Option<Vec<String>>),
}

/// Answers and cancellation. Dropping every clone cancels the connection
/// attempt, so keep it until the last event.
#[derive(Clone)]
pub struct ConnectControl {
    replies: mpsc::UnboundedSender<Reply>,
    cancel: Arc<watch::Sender<bool>>,
}

impl ConnectControl {
    /// Stops the attempt at any stage. The last event is `Failed(Cancelled)`.
    pub fn cancel(&self) {
        let _ = self.cancel.send(true);
    }

    /// `true` records the key in `known_hosts` and goes on.
    pub fn trust_host_key(&self, trust: bool) {
        let _ = self.replies.send(Reply::HostKey(trust));
    }

    /// `None` declines: a password prompt cancels, a key is given up.
    pub fn send_secret(&self, secret: Option<SecretText>) {
        let _ = self.replies.send(Reply::Secret(secret));
    }

    /// One answer per prompt line; `None` cancels.
    pub fn answer_prompt(&self, answers: Option<Vec<String>>) {
        let _ = self.replies.send(Reply::Prompt(answers));
    }
}

pub struct Connecting {
    pub events: Events<ConnectEvent>,
    pub control: ConnectControl,
}

/// Starts connecting and returns at once. Progress, questions and the result
/// arrive as events.
pub fn connect(host: &Host, options: ConnectOptions) -> Connecting {
    start(host, options, false)
}

/// Signs in to the host by key only, to learn whether the key lets in: no
/// password and no further step. The hosts on the way sign in as usual.
pub(super) fn connect_by_key_only(host: &Host, options: ConnectOptions) -> Connecting {
    start(host, options, true)
}

fn start(host: &Host, options: ConnectOptions, only_key: bool) -> Connecting {
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let (replies_tx, replies_rx) = mpsc::unbounded_channel();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let ctx = Ctx {
        events: events_tx,
        replies: Arc::new(tokio::sync::Mutex::new(replies_rx)),
        clock: Arc::new(PauseClock::default()),
        cancel: cancel_rx,
        timeout: options.timeout,
        jump: None,
        only_key,
    };
    let host = host.clone();
    runtime().spawn(async move {
        let mut cancel = ctx.cancel.clone();
        let life = Life::new();
        let mut originals = life.originals();
        let result = tokio::select! {
            result = run(&ctx, &host, &options, life.clone()) => result,
            _ = cancel.wait_for(|cancelled| *cancelled) => Err(SshError::Cancelled),
        };
        while let Some(text) = originals.try_recv() {
            ctx.log_line(text, true);
        }
        let event = match result {
            Ok(connected) => ConnectEvent::Connected(Box::new(connected)),
            Err(error) => {
                ctx.log_line(error.to_string(), true);
                ConnectEvent::Failed(error)
            }
        };
        let _ = ctx.events.send(event);
    });
    Connecting {
        events: Events::unbounded(events_rx),
        control: ConnectControl {
            replies: replies_tx,
            cancel: Arc::new(cancel_tx),
        },
    }
}

/// Time spent waiting for the user does not count against timeouts.
#[derive(Default)]
struct PauseClock {
    state: Mutex<(Duration, Option<Instant>)>,
}

impl PauseClock {
    fn paused_total(&self) -> Duration {
        let (total, since) = *self.state.lock().unwrap();
        total + since.map_or(Duration::ZERO, |since| since.elapsed())
    }

    fn is_paused(&self) -> bool {
        self.state.lock().unwrap().1.is_some()
    }

    fn pause(&self) -> PauseGuard<'_> {
        self.state.lock().unwrap().1 = Some(Instant::now());
        PauseGuard(self)
    }
}

struct PauseGuard<'a>(&'a PauseClock);

impl Drop for PauseGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        if let Some(since) = state.1.take() {
            state.0 += since.elapsed();
        }
    }
}

#[derive(Clone)]
struct Ctx {
    events: mpsc::UnboundedSender<ConnectEvent>,
    replies: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Reply>>>,
    clock: Arc<PauseClock>,
    cancel: watch::Receiver<bool>,
    timeout: Duration,
    /// Set while connecting to a host on the way.
    jump: Option<JumpHost>,
    only_key: bool,
}

impl Ctx {
    fn only_key(&self) -> bool {
        self.only_key && self.jump.is_none()
    }

    /// The way there is all one network step.
    fn stage(&self, stage: Stage) {
        if self.jump.is_some() {
            return;
        }
        let _ = self.events.send(ConnectEvent::Stage(stage));
    }

    fn log_line(&self, text: String, error: bool) {
        let time_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64);
        let text = match &self.jump {
            Some(jump) => format!("{}: {text}", jump.name),
            None => text,
        };
        let line = LogLine {
            time_ms,
            text,
            error,
        };
        let _ = self.events.send(ConnectEvent::Log(line));
    }

    fn log(&self, text: impl Into<String>) {
        self.log_line(text.into(), false);
    }

    /// Sends a question and waits for its answer, however long that takes.
    async fn ask<T>(
        &self,
        event: ConnectEvent,
        pick: impl Fn(Reply) -> Option<T>,
    ) -> Result<T, SshError> {
        let _pause = self.clock.pause();
        let mut replies = self.replies.lock().await;
        while replies.try_recv().is_ok() {}
        let _ = self.events.send(event);
        let mut cancel = self.cancel.clone();
        loop {
            tokio::select! {
                reply = replies.recv() => match reply.map(&pick) {
                    Some(Some(answer)) => return Ok(answer),
                    Some(None) => {}
                    None => return Err(SshError::Cancelled),
                },
                _ = cancel.wait_for(|cancelled| *cancelled) => return Err(SshError::Cancelled),
            }
        }
    }

    async fn ask_secret(
        &self,
        kind: SecretKind,
        retry: bool,
    ) -> Result<Option<SecretText>, SshError> {
        let event = ConnectEvent::Secret(SecretPrompt {
            kind,
            retry,
            jump: self.jump.clone(),
        });
        self.ask(event, |reply| match reply {
            Reply::Secret(secret) => Some(secret),
            _ => None,
        })
        .await
    }

    /// Runs a network step under the timeout.
    async fn step<F: Future>(&self, work: F) -> Result<F::Output, SshError> {
        let started = Instant::now();
        let paused_before = self.clock.paused_total();
        tokio::pin!(work);
        loop {
            let paused = self.clock.paused_total() - paused_before;
            let active = started.elapsed().saturating_sub(paused);
            let nap = if self.clock.is_paused() {
                Duration::from_millis(200)
            } else if active >= self.timeout {
                return Err(SshError::Timeout(session::whole_seconds(self.timeout)));
            } else {
                self.timeout - active
            };
            tokio::select! {
                output = &mut work => return Ok(output),
                _ = tokio::time::sleep(nap) => {}
            }
        }
    }
}

#[derive(Debug)]
pub(crate) enum HandlerError {
    Ssh(SshError),
    Russh(russh::Error),
}

impl From<russh::Error> for HandlerError {
    fn from(error: russh::Error) -> Self {
        Self::Russh(error)
    }
}

impl From<SshError> for HandlerError {
    fn from(error: SshError) -> Self {
        Self::Ssh(error)
    }
}

impl HandlerError {
    fn explain(self, life: &Life) -> SshError {
        match self {
            HandlerError::Ssh(error) => error,
            HandlerError::Russh(error) => life.translate(error),
        }
    }
}

/// The russh callbacks for one connection.
pub(crate) struct Client {
    ctx: Ctx,
    host: String,
    port: u16,
    known_hosts: PathBuf,
    life: Arc<Life>,
    greeted: bool,
}

impl Drop for Client {
    /// The session task owns the handler, so this runs however it ends.
    fn drop(&mut self) {
        let lost = t!("сервер или сеть оборвали соединение");
        self.life.close(Err(SshError::Disconnected(lost.into())));
    }
}

impl client::Handler for Client {
    type Error = HandlerError;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let ctx = &self.ctx;
        ctx.stage(Stage::HostKey);
        let (key, status) =
            known_hosts::check_presented(&self.known_hosts, &self.host, self.port, key)?;
        let algorithm = key.algorithm().as_str().to_string();
        let fingerprint = known_hosts::fingerprint(&key);
        ctx.log(t!(
            "Ключ сервера: {algorithm} {fingerprint}",
            algorithm = algorithm,
            fingerprint = fingerprint
        ));

        let kind = match status {
            HostKeyStatus::Revoked { line } => {
                return Err(SshError::HostKeyRevoked {
                    host: self.host.clone(),
                    algorithm,
                    fingerprint,
                    known_hosts: self.known_hosts.display().to_string(),
                    line,
                }
                .into());
            }
            HostKeyStatus::Known => {
                ctx.log(t!("Ключ совпал с записанным в known_hosts"));
                return Ok(true);
            }
            HostKeyStatus::Changed { line } => {
                return Err(SshError::HostKeyChanged {
                    host: self.host.clone(),
                    algorithm,
                    fingerprint,
                    known_hosts: self.known_hosts.display().to_string(),
                    line,
                }
                .into());
            }
            HostKeyStatus::Unknown => {
                ctx.log(t!("Сервер новый: его ключа нет в known_hosts"));
                HostKeyKind::New
            }
            HostKeyStatus::OtherAlgorithm { known } => {
                ctx.log(t!("В known_hosts для этого сервера записаны ключи других алгоритмов ({}), сравнить не с чем", known.join(", ")));
                HostKeyKind::OtherAlgorithm { known }
            }
        };
        let prompt = HostKeyPrompt {
            host: self.host.clone(),
            port: self.port,
            algorithm,
            fingerprint,
            kind,
            known_hosts: self.known_hosts.clone(),
            jump: ctx.jump.clone(),
        };
        let trusted = ctx
            .ask(ConnectEvent::HostKey(prompt), |reply| match reply {
                Reply::HostKey(trust) => Some(trust),
                _ => None,
            })
            .await?;
        if !trusted {
            return Err(SshError::HostKeyRejected.into());
        }
        match known_hosts::learn(&self.known_hosts, &self.host, self.port, &key) {
            Ok(()) => ctx.log(t!("Ключ сервера записан в known_hosts")),
            Err(error) => ctx.log_line(error.to_string(), true),
        }
        Ok(true)
    }

    async fn kex_done(
        &mut self,
        _shared_secret: Option<&[u8]>,
        _names: &russh::Names,
        session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        if !std::mem::replace(&mut self.greeted, true) {
            let id = String::from_utf8_lossy(session.remote_sshid()).into_owned();
            let id = id.strip_prefix("SSH-2.0-").unwrap_or(&id);
            self.ctx.log(t!("Сервер ответил: {id}", id = id));
        }
        Ok(())
    }

    async fn auth_banner(
        &mut self,
        banner: &str,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let banner = banner.trim();
        if !banner.is_empty() {
            self.ctx
                .log(t!("Сообщение сервера: {banner}", banner = banner));
        }
        Ok(())
    }

    async fn disconnected(
        &mut self,
        reason: client::DisconnectReason<Self::Error>,
    ) -> Result<(), Self::Error> {
        let error = match reason {
            client::DisconnectReason::ReceivedDisconnect(info) => {
                let message = info.message.trim();
                if !message.is_empty() {
                    self.life.original(message);
                }
                let too_many = message.to_lowercase().contains("too many authentication");
                SshError::Disconnected(match too_many {
                    true => t!("сервер закрыл соединение: слишком много попыток входа").into(),
                    false => t!("сервер закрыл соединение").into(),
                })
            }
            client::DisconnectReason::Error(error) => error.explain(&self.life),
        };
        self.life.close(Err(error));
        Ok(())
    }
}

fn home_ssh_dir() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".ssh"))
}

fn expand_home(path: &str) -> PathBuf {
    let rest = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\"));
    match (rest, std::env::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

async fn open_socket(
    ctx: &Ctx,
    life: &Life,
    address: &str,
    port: u16,
) -> Result<tokio::net::TcpStream, SshError> {
    let target = format!("{address}:{port}");
    let resolved = ctx
        .step(tokio::net::lookup_host((address, port)))
        .await?
        .map_err(|error| {
            life.original(error);
            SshError::HostNotFound(address.to_string())
        })?;
    let mut last = SshError::HostNotFound(address.to_string());
    for addr in resolved {
        match ctx.step(tokio::net::TcpStream::connect(addr)).await {
            Ok(Ok(socket)) => return Ok(socket),
            Ok(Err(error)) => {
                life.original(&error);
                last = match error.kind() {
                    std::io::ErrorKind::ConnectionRefused => {
                        SshError::ConnectionRefused(target.clone())
                    }
                    std::io::ErrorKind::TimedOut => {
                        SshError::Timeout(session::whole_seconds(ctx.timeout))
                    }
                    _ => SshError::Unreachable(target.clone(), io_text(&error)),
                }
            }
            Err(timeout) => last = timeout,
        }
    }
    Err(last)
}

/// Connects and signs in to one host, through `via` when it is given.
async fn enter(
    ctx: &Ctx,
    host: &Host,
    options: &ConnectOptions,
    life: Arc<Life>,
    via: Option<Session>,
) -> Result<Session, SshError> {
    let address = host.address.trim();
    let user = host.user.trim();
    if address.is_empty() {
        return Err(SshError::NoAddress);
    }
    if user.is_empty() {
        return Err(SshError::NoUser);
    }
    let known_hosts = options
        .known_hosts
        .clone()
        .or_else(known_hosts::default_path)
        .ok_or_else(|| SshError::KnownHosts(t!("не найдена домашняя папка").into()))?;

    let kept_key = match (&host.key_id, host.auth) {
        (Some(id), AuthMethod::Key) => Some(kept_text(ctx, options, id).await?),
        _ => None,
    };

    // A server hangs up on those who sign in for too long, so what will surely
    // be needed is taken from the store before that clock starts.
    let kept = Kept {
        ctx,
        host,
        options,
        password: OnceCell::new(),
        passphrase: OnceCell::new(),
    };
    match host.auth {
        AuthMethod::Password => drop(kept.get(Secret::Password).await?),
        AuthMethod::Key => {
            let locked = options.saved.is_some()
                && match &kept_key {
                    Some(found) => found.key.locked,
                    None => is_locked(&host.key_path).await,
                };
            if locked {
                drop(kept.get(Secret::Passphrase).await?);
            }
        }
    }

    ctx.log(t!("Адрес {}, порт {}", address, host.port));
    let socket: Box<dyn Stream> = match &via {
        Some(session) => {
            let handle = &session.inner.handle;
            // The far server sees the address of the one on the way.
            let opening =
                handle.channel_open_direct_tcpip(address, host.port.into(), "127.0.0.1", 0);
            let channel = ctx.step(opening).await?.map_err(|error| {
                life.original(&error);
                match error {
                    russh::Error::ChannelOpenFailure(_) => SshError::Unreachable(
                        format!("{address}:{}", host.port),
                        t!("промежуточный сервер не смог с ним соединиться").into(),
                    ),
                    error => session.inner.life.translate(error),
                }
            })?;
            Box::new(channel.into_stream())
        }
        None => {
            let socket = open_socket(ctx, &life, address, host.port).await?;
            let _ = socket.set_nodelay(true);
            Box::new(socket)
        }
    };

    let mut config = client::Config::default();
    config.keepalive_interval = options.keepalive;
    config.keepalive_max = 3;
    // Ask first for the key types already recorded, so the server presents a
    // key that can be compared with `known_hosts`.
    let recorded = known_hosts::known_algorithms(&known_hosts, address, host.port);
    let (mut first, mut rest): (Vec<_>, Vec<_>) =
        config.preferred.key.iter().cloned().partition(|offered| {
            recorded
                .iter()
                .any(|known| known == offered || known.clone().is_rsa() && offered.clone().is_rsa())
        });
    first.append(&mut rest);
    config.preferred.key = first.into();

    let handler = Client {
        ctx: ctx.clone(),
        host: address.to_string(),
        port: host.port,
        known_hosts,
        life: life.clone(),
        greeted: false,
    };
    let mut handle = ctx
        .step(client::connect_stream(Arc::new(config), socket, handler))
        .await?
        .map_err(|error| error.explain(&life))?;

    ctx.stage(Stage::Auth);
    let login = Login {
        ctx,
        life: &life,
        user,
        options,
        host,
        kept,
        kept_key,
    };
    login.run(&mut handle).await?;
    ctx.log(t!("Вход выполнен: {user}", user = user));
    Ok(Session::new(host, handle, life, via))
}

trait Stream: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Stream for T {}

/// Connects to the hosts on the way, using the connections that are open.
async fn pass(ctx: &Ctx, options: &ConnectOptions) -> Result<Option<Session>, SshError> {
    let via = &options.via;
    let open = |at: &usize| session::active_for(&via[*at].host);
    let last = (0..via.len()).rev().find_map(|at| Some((at, open(&at)?)));
    let (from, mut reached) = match last {
        Some((at, session)) => {
            let name = &via[at].host.name;
            ctx.log(t!(
                "Соединение с «{name}» уже открыто, иду через него",
                name = name
            ));
            (at + 1, Some(session))
        }
        None => (0, None),
    };
    for jump in &via[from..] {
        let host = &jump.host;
        ctx.log(t!("Сначала подключаюсь к «{}»", host.name));
        let mut on_way = ctx.clone();
        on_way.jump = Some(JumpHost {
            id: host.id.clone(),
            name: host.name.clone(),
            user: host.user.trim().to_string(),
        });
        let own = ConnectOptions {
            password: jump.password.clone(),
            passphrase: jump.passphrase.clone(),
            ..options.clone()
        };
        let life = Life::new();
        let mut originals = life.originals();
        let result = enter(&on_way, host, &own, life, reached.take()).await;
        while let Some(text) = originals.try_recv() {
            on_way.log_line(text, true);
        }
        reached = Some(result.map_err(|error| match error {
            SshError::Cancelled => SshError::Cancelled,
            error => SshError::Jump {
                id: host.id.clone(),
                name: host.name.clone(),
                error: Box::new(error),
            },
        })?);
    }
    Ok(reached)
}

async fn run(
    ctx: &Ctx,
    host: &Host,
    options: &ConnectOptions,
    life: Arc<Life>,
) -> Result<Connected, SshError> {
    // Going directly would send the password to whatever has this address here.
    if !leads_to(&options.via, host) {
        return Err(SshError::NoJump);
    }
    ctx.stage(Stage::Network);
    let via = pass(ctx, options).await?;
    let session = enter(ctx, host, options, life, via).await?;
    let command = host
        .blocks
        .then(|| super::blocks::command(options.folder.as_deref()));
    let shell = match options.shell {
        Some(size) => {
            ctx.stage(Stage::Terminal);
            Some(
                ctx.step(session::open_shell(session.clone(), size, command, true))
                    .await??,
            )
        }
        None => None,
    };
    if options.detect_os {
        let session = session.clone();
        runtime().spawn(async move {
            // Failing to recognise the system never affects the connection.
            let _ = session.detect_os_now().await;
        });
    }
    Ok(Connected { session, shell })
}

enum Outcome {
    Done,
    /// The server accepted this step and wants another one.
    Partial(MethodSet),
    Rejected,
}

fn names(methods: &MethodSet) -> String {
    let names: Vec<&'static str> = methods.iter().map(Into::into).collect();
    match names.is_empty() {
        true => t!("нет").into(),
        false => names.join(", "),
    }
}

fn load_key(path: &Path, passphrase: Option<&SecretText>) -> Loaded {
    match std::fs::read_to_string(path) {
        Ok(text) => Loaded::Found(kept::decode(&Zeroizing::new(text), passphrase)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Loaded::Missing,
        Err(error) => Loaded::Unreadable(io_text(&error), error.to_string()),
    }
}

/// Whether the key file set for a host needs a password.
async fn is_locked(key_path: &str) -> bool {
    let path = key_path.trim();
    if path.is_empty() {
        return false;
    }
    let path = expand_home(path);
    let file = tokio::task::spawn_blocking(move || load_key(&path, None)).await;
    matches!(file, Ok(Loaded::Found(Decoded::Encrypted)))
}

/// Where the text of a key comes from.
#[derive(Clone)]
enum KeySource {
    File(PathBuf),
    Kept(Arc<KeptText>),
}

/// A kept key, unsealed for this sign-in.
struct KeptText {
    key: KeptKey,
    text: Zeroizing<String>,
}

enum Loaded {
    Missing,
    /// The reason to show and the original text.
    Unreadable(String, String),
    Found(Decoded),
}

impl KeySource {
    fn load(&self, passphrase: Option<&SecretText>) -> Loaded {
        match self {
            Self::File(path) => load_key(path, passphrase),
            Self::Kept(kept) => match kept::decode(&kept.text, passphrase) {
                // What is sealed must be the key that is listed.
                Decoded::Key(key)
                    if !kept::can_sign(&key)
                        || key.fingerprint(HashAlg::Sha256).to_string() != kept.key.fingerprint =>
                {
                    Loaded::Unreadable(
                        t!("Файл этого ключа в Boxfish повреждён").into(),
                        "another key is sealed".into(),
                    )
                }
                decoded => Loaded::Found(decoded),
            },
        }
    }
}

/// Unseals the kept key of a host. The Keychain may ask the person, so this
/// is over before the server starts to wait.
async fn kept_text(
    ctx: &Ctx,
    options: &ConnectOptions,
    id: &str,
) -> Result<Arc<KeptText>, SshError> {
    // Never anything else instead of the key that was chosen.
    let keys = options.keys.clone().ok_or(SshError::KeptKeyGone)?;
    let id = id.to_string();
    let work = tokio::task::spawn_blocking(move || keys.text(&id));
    let patience = options.saved.as_ref().and_then(|saved| saved.patience);
    let done = patiently(ctx, patience, work).await?;
    let found = done.map_err(|_| SshError::Local(t!("внутренняя ошибка").into()))?;
    match found {
        Ok((key, text)) => Ok(Arc::new(KeptText { key, text })),
        Err(KeyError::Gone) => Err(SshError::KeptKeyGone),
        Err(error) => Err(SshError::Local(error.to_string())),
    }
}

/// Waits for what the store of secrets is needed for, and says so when it
/// takes long.
async fn patiently<F: Future>(
    ctx: &Ctx,
    patience: Option<Duration>,
    work: F,
) -> Result<F::Output, SshError> {
    let _pause = ctx.clock.pause();
    let mut work = std::pin::pin!(work);
    if let Ok(done) = tokio::time::timeout(STORE_NOTICE, &mut work).await {
        return Ok(done);
    }
    ctx.log(secrets::waits_text());
    let _ = ctx.events.send(ConnectEvent::StoreAsks(true));
    let done = match patience {
        None => work.await,
        Some(patience) => {
            let left = patience.saturating_sub(STORE_NOTICE);
            tokio::time::timeout(left, work)
                .await
                .map_err(|_| SshError::StoreSilent(session::whole_seconds(patience)))?
        }
    };
    let _ = ctx.events.send(ConnectEvent::StoreAsks(false));
    Ok(done)
}

/// The secrets of one host while it is signed in to. The store is asked for
/// each at most once: a second question would follow a refusal.
struct Kept<'a> {
    ctx: &'a Ctx,
    host: &'a Host,
    options: &'a ConnectOptions,
    password: OnceCell<Option<SecretText>>,
    passphrase: OnceCell<Option<SecretText>>,
}

impl Kept<'_> {
    async fn get(&self, secret: Secret) -> Result<Option<SecretText>, SshError> {
        let (cell, known) = match secret {
            Secret::Password => (&self.password, &self.options.password),
            Secret::Passphrase => (&self.passphrase, &self.options.passphrase),
        };
        cell.get_or_try_init(|| async {
            match &self.options.saved {
                _ if known.is_some() => Ok(known.clone()),
                Some(saved) if saved.skip.as_ref() != Some(&self.host.id) => {
                    self.look_up(saved, secret).await
                }
                _ => Ok(None),
            }
        })
        .await
        .cloned()
    }

    async fn look_up(&self, saved: &Saved, secret: Secret) -> Result<Option<SecretText>, SshError> {
        // The password of a kept key is saved under the key, once for all hosts.
        let id = match (secret, &self.host.key_id) {
            (Secret::Passphrase, Some(key)) if self.host.auth == AuthMethod::Key => key.clone(),
            _ => self.host.id.clone(),
        };
        let mut answer = std::pin::pin!(secrets::aside(&saved.store, move |store, wanted| {
            store.get(&id, secret, wanted)
        }));
        let found = match tokio::time::timeout(STORE_NOTICE, &mut answer).await {
            Ok(found) => found,
            Err(_) => {
                self.ctx.log(secrets::waits_text());
                let _ = self.ctx.events.send(ConnectEvent::StoreAsks(true));
                let found = match saved.patience {
                    None => answer.await,
                    Some(patience) => {
                        let left = patience.saturating_sub(STORE_NOTICE);
                        // Dropping the question makes a late answer nobody's.
                        tokio::time::timeout(left, answer)
                            .await
                            .map_err(|_| SshError::StoreSilent(session::whole_seconds(patience)))?
                    }
                };
                if found.is_ok() || saved.patience.is_none() {
                    let _ = self.ctx.events.send(ConnectEvent::StoreAsks(false));
                }
                found
            }
        };
        match found {
            Ok(secret) => Ok(secret.map(SecretText::from)),
            Err(error) => {
                self.ctx.log_line(error_text(&error), true);
                match saved.patience {
                    Some(_) => Err(SshError::StoreRefused),
                    None => Ok(None),
                }
            }
        }
    }
}

type Agent = AgentClient<Box<dyn keys::agent::client::AgentStream + Send + Unpin>>;

/// The system SSH agent. The only platform-specific part of connecting.
async fn connect_agent(path: Option<&str>) -> Option<Agent> {
    #[cfg(windows)]
    {
        let pipe = path.unwrap_or(r"\\.\pipe\openssh-ssh-agent");
        AgentClient::connect_named_pipe(pipe)
            .await
            .ok()
            .map(AgentClient::dynamic)
    }
    #[cfg(unix)]
    {
        let agent = match path {
            Some(path) => AgentClient::connect_uds(path).await,
            None => AgentClient::connect_env().await,
        };
        agent.ok().map(AgentClient::dynamic)
    }
}

/// Servers count every offered key as an attempt and hang up after a few.
const MAX_AGENT_KEYS: usize = 4;
const MAX_SECRET_TRIES: usize = 3;

struct Login<'a> {
    ctx: &'a Ctx,
    life: &'a Life,
    user: &'a str,
    options: &'a ConnectOptions,
    host: &'a Host,
    kept: Kept<'a>,
    kept_key: Option<Arc<KeptText>>,
}

impl Login<'_> {
    /// A rejection right after the server hung up is a lost connection.
    fn still_connected(&self, handle: &Handle) -> Result<(), SshError> {
        match handle.is_closed() {
            true => Err(self.life.error()),
            false => Ok(()),
        }
    }

    fn outcome(&self, handle: &Handle, result: AuthResult) -> Result<Outcome, SshError> {
        match result {
            AuthResult::Success => Ok(Outcome::Done),
            AuthResult::Failure {
                remaining_methods,
                partial_success: true,
            } => Ok(Outcome::Partial(remaining_methods)),
            AuthResult::Failure { .. } => self.still_connected(handle).map(|()| Outcome::Rejected),
        }
    }

    async fn run(&self, handle: &mut Handle) -> Result<(), SshError> {
        let ctx = self.ctx;
        let probe = ctx
            .step(handle.authenticate_none(self.user))
            .await?
            .map_err(|error| self.life.translate(error))?;
        let mut methods = match probe {
            AuthResult::Success if ctx.only_key() => return Err(SshError::KeyUnchecked),
            AuthResult::Success => {
                ctx.log(t!("Сервер пустил без проверки"));
                return Ok(());
            }
            AuthResult::Failure {
                remaining_methods, ..
            } => remaining_methods,
        };
        self.still_connected(handle)?;
        ctx.log(t!("Способы входа: {}", names(&methods)));

        let mut outcome = match self.host.auth {
            AuthMethod::Key => self.with_keys(handle, &methods).await?,
            AuthMethod::Password => self.with_password(handle, &methods).await?,
        };
        for _ in 0..3 {
            match outcome {
                Outcome::Done => return Ok(()),
                Outcome::Rejected => return Err(SshError::AuthFailed),
                Outcome::Partial(_) if ctx.only_key() => return Err(SshError::KeyNeedsMore),
                Outcome::Partial(next) => methods = next,
            }
            ctx.log(t!("Сервер просит ещё один шаг: {}", names(&methods)));
            outcome = if methods.contains(&MethodKind::KeyboardInteractive) {
                self.interactive(handle, None).await?.0
            } else if methods.contains(&MethodKind::Password) {
                self.with_password(handle, &methods).await?
            } else {
                return Err(SshError::AuthFailed);
            };
        }
        Err(SshError::AuthFailed)
    }

    /// Reads a key file, asking for the passphrase when it is encrypted.
    /// `Ok(None)` means the user declined to give one.
    async fn unlock(&self, source: &KeySource) -> Result<Option<PrivateKey>, SshError> {
        let (shown, key_id) = match source {
            KeySource::File(path) => (path.display().to_string(), None),
            KeySource::Kept(kept) => (kept.key.name.clone(), Some(kept.key.id.clone())),
        };
        let mut passphrase = None;
        let mut looked = false;
        let mut asked = 0;
        loop {
            let attempt = passphrase.clone();
            let from = source.clone();
            let loaded = tokio::task::spawn_blocking(move || from.load(attempt.as_ref()))
                .await
                .map_err(|error| {
                    self.life.original(error);
                    SshError::KeyUnreadable(shown.clone(), t!("внутренняя ошибка").into())
                })?;
            let unreadable = |reason: &str, original: String| {
                self.life.original(original);
                Err(SshError::KeyUnreadable(shown.clone(), reason.into()))
            };
            let retry = match loaded {
                Loaded::Missing => return Err(SshError::KeyNotFound(shown)),
                Loaded::Unreadable(reason, original) => return unreadable(&reason, original),
                Loaded::Found(decoded) => match decoded {
                    Decoded::Key(key) => return Ok(Some(*key)),
                    Decoded::Broken(reason, original) => return unreadable(reason, original),
                    Decoded::Public => {
                        let error = KeyError::PublicKey.to_string();
                        return unreadable(&error, "a public key".into());
                    }
                    Decoded::Certificate => {
                        let error = KeyError::Certificate.to_string();
                        return unreadable(&error, "a certificate".into());
                    }
                    // The store is asked only once the key turns out to need it.
                    Decoded::Encrypted if !std::mem::replace(&mut looked, true) => {
                        passphrase = self.kept.get(Secret::Passphrase).await?;
                        if passphrase.is_some() {
                            continue;
                        }
                        false
                    }
                    Decoded::Encrypted => false,
                    Decoded::WrongPassphrase => true,
                },
            };
            if asked == MAX_SECRET_TRIES {
                return Err(SshError::WrongPassphrase(shown));
            }
            self.ctx.log(match retry {
                true => t!("Пароль не подошёл к ключу {shown}", shown = shown),
                false => t!("Ключ {shown} зашифрован, нужен пароль ключа", shown = shown),
            });
            let kind = SecretKind::Passphrase {
                key_path: shown.clone(),
                key_id: key_id.clone(),
            };
            passphrase = match self.ctx.ask_secret(kind, retry).await? {
                Some(secret) => Some(secret),
                None => return Ok(None),
            };
            asked += 1;
        }
    }

    async fn with_keys(
        &self,
        handle: &mut Handle,
        methods: &MethodSet,
    ) -> Result<Outcome, SshError> {
        let ctx = self.ctx;
        if !methods.contains(&MethodKind::PublicKey) {
            return Err(SshError::KeyNotAllowed(names(methods)));
        }
        if let Some(kept) = &self.kept_key {
            return self.with_kept(handle, KeySource::Kept(kept.clone())).await;
        }
        let explicit = self.host.key_path.trim();
        let mut offered = false;

        if explicit.is_empty() && self.options.use_agent {
            match self.with_agent(handle, &mut offered).await? {
                Outcome::Rejected => {}
                done => return Ok(done),
            }
        }

        let files: Vec<PathBuf> = if explicit.is_empty() {
            let dir = self.options.ssh_dir.clone().or_else(home_ssh_dir);
            ["id_ed25519", "id_ecdsa", "id_rsa"]
                .iter()
                .filter_map(|name| Some(dir.as_ref()?.join(name)))
                .filter(|path| path.is_file())
                .collect()
        } else {
            vec![expand_home(explicit)]
        };

        for path in files {
            let shown = path.display().to_string();
            let key = match self.unlock(&KeySource::File(path)).await {
                Ok(Some(key)) => key,
                Ok(None) if explicit.is_empty() => continue,
                Ok(None) => return Err(SshError::KeyEncrypted(shown)),
                // A broken default key must not stop the others from being tried.
                Err(error) if explicit.is_empty() && error != SshError::Cancelled => {
                    ctx.log_line(error.to_string(), true);
                    continue;
                }
                Err(error) => return Err(error),
            };
            offered = true;
            match self.offer(handle, key, &shown).await? {
                Outcome::Rejected => {}
                done => return Ok(done),
            }
        }
        Err(match offered {
            true => SshError::KeyRejected,
            false => SshError::NoKeys,
        })
    }

    /// The kept key of the host and nothing else.
    async fn with_kept(&self, handle: &mut Handle, source: KeySource) -> Result<Outcome, SshError> {
        let shown = self
            .kept_key
            .as_ref()
            .map_or_else(String::new, |kept| kept.key.name.clone());
        let Some(key) = self.unlock(&source).await? else {
            return Err(SshError::KeyEncrypted(shown));
        };
        match self.offer(handle, key, &shown).await? {
            Outcome::Rejected => Err(SshError::KeyRejected),
            done => Ok(done),
        }
    }

    async fn offer(
        &self,
        handle: &mut Handle,
        key: PrivateKey,
        shown: &str,
    ) -> Result<Outcome, SshError> {
        let ctx = self.ctx;
        let hash = match key.algorithm().is_rsa() {
            true => self.rsa_hash(handle).await,
            false => None,
        };
        ctx.log(t!("Пробую ключ {shown}", shown = shown));
        let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
        let result = ctx
            .step(handle.authenticate_publickey(self.user, key))
            .await?
            .map_err(|error| self.life.translate(error))?;
        let outcome = self.outcome(handle, result)?;
        if matches!(outcome, Outcome::Rejected) {
            ctx.log(t!("Сервер не принял ключ {shown}", shown = shown));
        }
        Ok(outcome)
    }

    async fn rsa_hash(&self, handle: &Handle) -> Option<HashAlg> {
        match handle.best_supported_rsa_hash().await {
            Ok(Some(hash)) => hash,
            // The server did not say: every modern one takes SHA-256.
            _ => Some(HashAlg::Sha256),
        }
    }

    async fn with_agent(
        &self,
        handle: &mut Handle,
        offered: &mut bool,
    ) -> Result<Outcome, SshError> {
        let ctx = self.ctx;
        let Ok(Some(mut agent)) = ctx
            .step(connect_agent(self.options.agent_path.as_deref()))
            .await
        else {
            return Ok(Outcome::Rejected);
        };
        let Ok(Ok(identities)) = ctx.step(agent.request_identities()).await else {
            ctx.log(t!("SSH-агент не ответил"));
            return Ok(Outcome::Rejected);
        };
        ctx.log(t!("Ключей в SSH-агенте: {}", identities.len()));
        for identity in identities.into_iter().take(MAX_AGENT_KEYS) {
            let key = identity.public_key().into_owned();
            let hash = match key.algorithm().is_rsa() {
                true => self.rsa_hash(handle).await,
                false => None,
            };
            let shown = known_hosts::fingerprint(&key);
            ctx.log(t!("Пробую ключ из агента {shown}", shown = shown));
            *offered = true;
            let result = ctx
                .step(handle.authenticate_publickey_with(self.user, key, hash, &mut agent))
                .await?;
            match result {
                Ok(result) => match self.outcome(handle, result)? {
                    Outcome::Rejected => {
                        ctx.log(t!("Сервер не принял ключ {shown}", shown = shown))
                    }
                    done => return Ok(done),
                },
                Err(_) => {
                    self.still_connected(handle)?;
                    ctx.log(t!("Агент не подписал запрос ключом {shown}", shown = shown));
                }
            }
        }
        Ok(Outcome::Rejected)
    }

    async fn with_password(
        &self,
        handle: &mut Handle,
        methods: &MethodSet,
    ) -> Result<Outcome, SshError> {
        let ctx = self.ctx;
        let plain = methods.contains(&MethodKind::Password);
        if !plain && !methods.contains(&MethodKind::KeyboardInteractive) {
            return Err(SshError::PasswordNotAllowed(names(methods)));
        }
        let saved = self.kept.get(Secret::Password).await?;
        for attempt in 0..MAX_SECRET_TRIES {
            let password = match (&saved, attempt) {
                (Some(saved), 0) => saved.clone(),
                _ => match ctx.ask_secret(SecretKind::Password, attempt > 0).await? {
                    Some(password) => password,
                    None => return Err(SshError::Cancelled),
                },
            };
            let (outcome, asked_more) = if plain {
                let result = ctx
                    .step(handle.authenticate_password(self.user, password.expose()))
                    .await?
                    .map_err(|error| self.life.translate(error))?;
                (self.outcome(handle, result)?, false)
            } else {
                self.interactive(handle, Some(password)).await?
            };
            match outcome {
                Outcome::Rejected if asked_more => return Err(SshError::AuthFailed),
                Outcome::Rejected => ctx.log(t!("Сервер не принял пароль")),
                done => return Ok(done),
            }
            // A saved password is not asked again: the caller decides what next.
            if saved.is_some() {
                break;
            }
        }
        Err(SshError::WrongPassword)
    }

    /// Keyboard-interactive. A lone hidden prompt is answered with the
    /// password; anything else goes to the user. The flag tells whether the
    /// user was asked.
    async fn interactive(
        &self,
        handle: &mut Handle,
        mut password: Option<SecretText>,
    ) -> Result<(Outcome, bool), SshError> {
        let ctx = self.ctx;
        let mut asked = false;
        let mut reply = ctx
            .step(handle.authenticate_keyboard_interactive_start(self.user, None))
            .await?
            .map_err(|error| self.life.translate(error))?;
        for _ in 0..10 {
            let (name, instructions, prompts) = match reply {
                KeyboardInteractiveAuthResponse::Success => return Ok((Outcome::Done, asked)),
                KeyboardInteractiveAuthResponse::Failure {
                    remaining_methods,
                    partial_success: true,
                } => {
                    return Ok((Outcome::Partial(remaining_methods), asked));
                }
                KeyboardInteractiveAuthResponse::Failure { .. } => {
                    self.still_connected(handle)?;
                    return Ok((Outcome::Rejected, asked));
                }
                KeyboardInteractiveAuthResponse::InfoRequest {
                    name,
                    instructions,
                    prompts,
                } => (name, instructions, prompts),
            };
            let lone_hidden = prompts.len() == 1 && !prompts[0].echo;
            let answers = match password.take().filter(|_| lone_hidden) {
                Some(password) => {
                    ctx.log(t!("Сервер спросил пароль, отправляю сохранённый"));
                    vec![password.expose().to_string()]
                }
                None if prompts.is_empty() => Vec::new(),
                None => {
                    asked = true;
                    ctx.log(t!("Сервер задал вопрос, жду ответа"));
                    let count = prompts.len();
                    let prompt = AuthPrompt {
                        name,
                        instructions,
                        prompts: prompts
                            .into_iter()
                            .map(|prompt| PromptLine {
                                text: prompt.prompt,
                                echo: prompt.echo,
                            })
                            .collect(),
                        jump: ctx.jump.clone(),
                    };
                    let answers = ctx
                        .ask(ConnectEvent::Prompt(prompt), |reply| match reply {
                            Reply::Prompt(answers) => Some(answers),
                            _ => None,
                        })
                        .await?;
                    let mut answers = answers.ok_or(SshError::Cancelled)?;
                    answers.resize(count, String::new());
                    answers
                }
            };
            reply = ctx
                .step(handle.authenticate_keyboard_interactive_respond(answers))
                .await?
                .map_err(|error| self.life.translate(error))?;
        }
        Err(SshError::AuthFailed)
    }
}
