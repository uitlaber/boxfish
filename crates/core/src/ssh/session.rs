//! One SSH connection, shared by the shell, commands, SFTP and tunnels.

use super::connect::Client;
use super::error::from_russh;
use super::forward::{self, ForwardSpec, Tunnel};
use super::info::{self, ServerInfo};
use super::sftp::{Sftp, SftpCore};
use super::stats::{self, ServerStats};
use super::{Events, SshError, Task, os, runtime};
use crate::model::{Host, OsInfo};
use russh::client::Msg;
use russh::{Channel, ChannelMsg, ChannelWriteHalf, Disconnect, Sig};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

pub(crate) type Handle = russh::client::Handle<Client>;

/// `Ok` means we closed the connection ourselves.
type Closed = Result<(), SshError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// The server's system was recognised.
    Os(OsInfo),
    /// The connection is gone. `None` means it was closed from this side.
    Closed(Option<SshError>),
}

/// Whether the connection is alive, and who wants to know when it dies.
pub(crate) struct Life {
    state: watch::Sender<Option<Closed>>,
    listeners: Mutex<Vec<mpsc::UnboundedSender<SessionEvent>>>,
    os: Mutex<Option<OsInfo>>,
    originals: Mutex<Vec<mpsc::UnboundedSender<String>>>,
}

impl Life {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: watch::Sender::new(None),
            listeners: Mutex::new(Vec::new()),
            os: Mutex::new(None),
            originals: Mutex::new(Vec::new()),
        })
    }

    /// The first reason wins.
    pub(crate) fn close(&self, how: Closed) {
        let event = SessionEvent::Closed(how.clone().err());
        let changed = self.state.send_if_modified(|state| {
            let first = state.is_none();
            if first {
                *state = Some(how);
            }
            first
        });
        if changed {
            for listener in self.listeners.lock().unwrap().drain(..) {
                let _ = listener.send(event.clone());
            }
        }
    }

    pub(crate) fn closed(&self) -> Option<Closed> {
        self.state.borrow().clone()
    }

    /// The error for an operation that found the connection dead.
    pub(crate) fn error(&self) -> SshError {
        match self.closed() {
            Some(Err(error)) => error,
            _ => SshError::closed(),
        }
    }

    pub(crate) async fn wait_closed(&self) {
        let mut state = self.state.subscribe();
        let _ = state.wait_for(Option::is_some).await;
    }

    /// Keeps the words of a library or the server for the connection log.
    pub(crate) fn original(&self, text: impl std::fmt::Display) {
        let text = t!("Исходный текст ошибки: {text}", text = text);
        self.originals
            .lock()
            .unwrap()
            .retain(|listener| listener.send(text.clone()).is_ok());
    }

    pub(crate) fn originals(&self) -> Events<String> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.originals.lock().unwrap().push(tx);
        Events::unbounded(rx)
    }

    /// The error in Russian; its original text goes to the log.
    pub(crate) fn translate(&self, error: russh::Error) -> SshError {
        self.original(&error);
        from_russh(&error)
    }

    fn set_os(&self, os: OsInfo) {
        *self.os.lock().unwrap() = Some(os.clone());
        self.listeners
            .lock()
            .unwrap()
            .retain(|listener| listener.send(SessionEvent::Os(os.clone())).is_ok());
    }

    fn subscribe(&self) -> Events<SessionEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut listeners = self.listeners.lock().unwrap();
        if let Some(os) = self.os.lock().unwrap().clone() {
            let _ = tx.send(SessionEvent::Os(os));
        }
        match self.closed() {
            Some(how) => {
                let _ = tx.send(SessionEvent::Closed(how.err()));
            }
            None => listeners.push(tx),
        }
        Events::unbounded(rx)
    }
}

pub(crate) struct Inner {
    host_id: String,
    /// Where this connection really goes, whatever the host says by now.
    address: String,
    port: u16,
    user: String,
    /// The connection this one goes through, held open by it.
    via: Option<Session>,
    pub(crate) handle: Handle,
    pub(crate) life: Arc<Life>,
    sftp: tokio::sync::Mutex<Option<Arc<SftpCore>>>,
    /// Running commands that end together with their task.
    ending: watch::Sender<usize>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.life.close(Ok(()));
        let mut registry = registry().lock().unwrap();
        if let Some(known) = registry.get_mut(&self.host_id) {
            known.retain(|other| other.strong_count() > 0);
            if known.is_empty() {
                registry.remove(&self.host_id);
            }
        }
    }
}

/// Every connection by host id, oldest first. Holds none of them open.
type Registry = HashMap<String, Vec<Weak<Inner>>>;

fn registry() -> &'static Mutex<Registry> {
    static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

fn newest(host_id: &str, fits: impl Fn(&Session) -> bool) -> Option<Session> {
    // Dropping the last hold on a connection locks the registry, so the
    // sessions are looked at only after the lock is released.
    let known: Vec<Session> = {
        let registry = registry().lock().unwrap();
        let known = registry.get(host_id)?.iter().rev();
        known
            .filter_map(Weak::upgrade)
            .map(|inner| Session { inner })
            .collect()
    };
    known
        .into_iter()
        .find(|session| session.is_alive() && fits(session))
}

/// The newest live connection made for a host, wherever it leads by now.
/// To use a connection take [`active_for`].
pub fn active(host_id: &str) -> Option<Session> {
    newest(host_id, |_| true)
}

/// The newest live connection to where the host points now. The window and
/// the MCP server find each other's connection here instead of opening a
/// second one.
pub fn active_for(host: &Host) -> Option<Session> {
    newest(&host.id, |session| session.matches(host))
}

/// A live SSH connection. Clones share it; it closes when the last clone
/// (including those held by shells, SFTP and tunnels) is dropped.
#[derive(Clone)]
pub struct Session {
    pub(crate) inner: Arc<Inner>,
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("host_id", &self.inner.host_id)
            .field("alive", &self.is_alive())
            .finish()
    }
}

impl Session {
    pub(crate) fn new(host: &Host, handle: Handle, life: Arc<Life>, via: Option<Session>) -> Self {
        let host_id = host.id.clone();
        let inner = Arc::new(Inner {
            host_id: host_id.clone(),
            address: host.address.trim().to_string(),
            port: host.port,
            user: host.user.trim().to_string(),
            via,
            handle,
            life,
            sftp: tokio::sync::Mutex::new(None),
            ending: watch::Sender::new(0),
        });
        registry()
            .lock()
            .unwrap()
            .entry(host_id)
            .or_default()
            .push(Arc::downgrade(&inner));
        Self { inner }
    }

    pub fn host_id(&self) -> &str {
        &self.inner.host_id
    }

    /// `user@address`, with the port when it is not 22: the server this
    /// connection was made to, in the form of [`Host::target`].
    pub fn target(&self) -> String {
        let mut host = Host::new("", self.inner.address.clone());
        host.port = self.inner.port;
        host.user = self.inner.user.clone();
        host.target()
    }

    /// Whether the host still points where this connection goes. A host can
    /// be edited while its connection stays open; the id alone does not tell.
    pub fn matches(&self, host: &Host) -> bool {
        host.id == self.inner.host_id
            && host.address.trim() == self.inner.address
            && host.port == self.inner.port
            && host.user.trim() == self.inner.user
            // The same address may be another server on another network.
            && host.via.as_deref() == self.inner.via.as_ref().map(Session::host_id)
    }

    pub fn is_alive(&self) -> bool {
        self.inner.life.closed().is_none() && !self.inner.handle.is_closed()
    }

    pub fn os(&self) -> Option<OsInfo> {
        self.inner.life.os.lock().unwrap().clone()
    }

    /// A new subscriber first gets what is already known (the system, a
    /// closed connection), then everything that happens later.
    pub fn subscribe(&self) -> Events<SessionEvent> {
        self.inner.life.subscribe()
    }

    /// Errors from now on in the words of the library or the server, ready
    /// for the connection log. [`SshError`] itself is always in Russian.
    pub fn originals(&self) -> Events<String> {
        self.inner.life.originals()
    }

    /// Closes the connection for every clone. Commands that end with their
    /// task get a moment to tell the server so: a command without a terminal
    /// outlives its connection.
    pub fn disconnect(&self) {
        self.inner.life.close(Ok(()));
        let session = self.clone();
        runtime().spawn(async move {
            let mut ending = session.inner.ending.subscribe();
            let ended = ending.wait_for(|commands| *commands == 0);
            let _ = tokio::time::timeout(END_COMMANDS, ended).await;
            let _ = session
                .inner
                .handle
                .disconnect(Disconnect::ByApplication, "", "")
                .await;
        });
    }

    /// With `blocks` the shell marks where its commands begin and end.
    pub fn open_shell(&self, size: PtySize, blocks: bool) -> Task<Shell> {
        let session = self.clone();
        let command = blocks.then(|| super::blocks::command(None));
        Task::spawn(async move { open_shell(session, size, command, true).await })
    }

    /// A shell with marks that starts in `folder` when it is still there.
    pub fn open_shell_in(&self, size: PtySize, folder: Option<&str>) -> Task<Shell> {
        let session = self.clone();
        let command = super::blocks::command(folder);
        Task::spawn(async move { open_shell(session, size, Some(command), true).await })
    }

    pub fn exec(&self, command: impl Into<String>, options: ExecOptions) -> Task<ExecOutput> {
        let session = self.clone();
        let command = command.into();
        Task::spawn(async move { exec(&session, &command, options).await })
    }

    /// Asks the server what system it runs. `Ok(None)` when it did not say.
    pub fn detect_os(&self) -> Task<Option<OsInfo>> {
        let session = self.clone();
        Task::spawn(async move { session.detect_os_now().await })
    }

    /// How busy the server is now. `Ok(None)` when it did not say.
    pub fn stats(&self) -> Task<Option<ServerStats>> {
        let session = self.clone();
        Task::spawn(async move {
            let options = ExecOptions {
                timeout: Duration::from_secs(10),
                max_output: 256 * 1024,
                ..ExecOptions::default()
            };
            let output = exec(&session, stats::PROBE, options).await?;
            Ok(stats::parse_stats(&output.stdout_text()))
        })
    }

    /// What the server is and how it is doing, from one fixed command.
    pub fn server_info(&self) -> Task<ServerInfo> {
        let session = self.clone();
        Task::spawn(async move {
            let options = ExecOptions {
                timeout: Duration::from_secs(20),
                max_output: 256 * 1024,
                stdin: None,
                end_when_dropped: false,
            };
            let output = exec(&session, &info::command(), options).await?;
            Ok(info::parse_info(&output.stdout_text()))
        })
    }

    pub(crate) async fn detect_os_now(&self) -> Result<Option<OsInfo>, SshError> {
        let options = ExecOptions {
            timeout: Duration::from_secs(10),
            max_output: 64 * 1024,
            stdin: None,
            end_when_dropped: false,
        };
        let output = exec(self, os::PROBE, options).await?;
        let found = os::parse_os(&output.stdout_text());
        if let Some(os) = &found {
            self.inner.life.set_os(os.clone());
        }
        Ok(found)
    }

    /// The SFTP channel is opened once and shared.
    pub fn sftp(&self) -> Task<Sftp> {
        let session = self.clone();
        Task::spawn(async move {
            let mut slot = session.inner.sftp.lock().await;
            let core = match slot.as_ref() {
                Some(core) if !core.is_closed() => core.clone(),
                _ => {
                    let channel = session.open_channel().await?;
                    let core = Arc::new(SftpCore::open(channel, &session.inner.life).await?);
                    *slot = Some(core.clone());
                    core
                }
            };
            drop(slot);
            Ok(Sftp::new(core, session))
        })
    }

    /// Listens on 127.0.0.1 and forwards every connection to the remote side.
    pub fn forward_local(&self, spec: ForwardSpec) -> Task<Tunnel> {
        let session = self.clone();
        Task::spawn(async move { forward::start(session, spec).await })
    }

    pub(crate) fn check_alive(&self) -> Result<(), SshError> {
        match self.is_alive() {
            true => Ok(()),
            false => Err(self.inner.life.error()),
        }
    }

    pub(crate) fn fail(&self, error: russh::Error) -> SshError {
        match self.inner.life.closed() {
            Some(Err(lost)) => lost,
            _ => self.inner.life.translate(error),
        }
    }

    pub(crate) async fn open_channel(&self) -> Result<Channel<Msg>, SshError> {
        self.check_alive()?;
        self.inner
            .handle
            .channel_open_session()
            .await
            .map_err(|error| self.fail(error))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PtySize {
    pub cols: u16,
    pub rows: u16,
}

impl Default for PtySize {
    fn default() -> Self {
        Self { cols: 80, rows: 24 }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellEvent {
    Output(Vec<u8>),
    /// The remote program ended. The channel closes right after.
    Exit {
        code: Option<u32>,
        signal: Option<String>,
    },
    /// Always the last event. `Some` means the connection was lost.
    Closed(Option<SshError>),
}

enum ShellInput {
    Data(Vec<u8>),
    Resize(PtySize),
}

/// Input side of a shell. Dropping every clone closes the shell.
#[derive(Clone)]
pub struct ShellHandle {
    input: mpsc::UnboundedSender<ShellInput>,
    /// Apart from `input`, which may be stuck behind a server that does not read.
    closing: Arc<watch::Sender<bool>>,
}

impl ShellHandle {
    /// Never blocks. `false` means the shell is already closed.
    pub fn write(&self, bytes: impl Into<Vec<u8>>) -> bool {
        !*self.closing.borrow() && self.input.send(ShellInput::Data(bytes.into())).is_ok()
    }

    pub fn resize(&self, size: PtySize) -> bool {
        self.input.send(ShellInput::Resize(size)).is_ok()
    }

    /// Closes only this shell; what was written before still goes out. The
    /// rest of the connection lives while someone else uses it.
    pub fn close(&self) {
        self.closing.send_replace(true);
    }

    pub fn is_closed(&self) -> bool {
        *self.closing.borrow() || self.input.is_closed()
    }
}

/// An interactive shell on a PTY. Output is delivered with backpressure:
/// while `events` is not read, the server is not asked for more.
pub struct Shell {
    pub handle: ShellHandle,
    pub events: Events<ShellEvent>,
}

const OUTPUT_CHUNK: usize = 32 * 1024;
const OUTPUT_QUEUE: usize = 32;
/// How long a closed shell may still send what was written before.
const CLOSE_FLUSH: Duration = Duration::from_secs(1);

/// Waits for the reply to a channel request, keeping any early output.
pub(crate) async fn confirmed(
    channel: &mut Channel<Msg>,
    early: &mut Vec<u8>,
) -> Result<bool, SshError> {
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(true),
            Some(ChannelMsg::Failure) => return Ok(false),
            Some(ChannelMsg::Data { data }) => early.extend_from_slice(&data),
            Some(ChannelMsg::Close) | None => return Err(SshError::closed()),
            Some(_) => {}
        }
    }
}

/// With `command` that program runs on the terminal; with `fallback` a server
/// that will not run it gives its usual shell instead.
pub(crate) async fn open_shell(
    session: Session,
    size: PtySize,
    command: Option<String>,
    fallback: bool,
) -> Result<Shell, SshError> {
    let mut channel = session.open_channel().await?;
    let mut early = Vec::new();
    let refused = |what: &str| SshError::ChannelRefused(what.to_string());
    channel
        .request_pty(
            true,
            "xterm-256color",
            size.cols.into(),
            size.rows.into(),
            0,
            0,
            &[],
        )
        .await
        .map_err(|error| session.fail(error))?;
    if !confirmed(&mut channel, &mut early)
        .await
        .map_err(|_| session.inner.life.error())?
    {
        return Err(refused(t!("сервер не дал терминал")));
    }
    let mut started = false;
    let usual = fallback || command.is_none();
    if let Some(command) = command {
        channel
            .exec(true, command)
            .await
            .map_err(|error| session.fail(error))?;
        started = confirmed(&mut channel, &mut early)
            .await
            .map_err(|_| session.inner.life.error())?;
    }
    // A server that takes no commands still gives the usual shell.
    if !started && usual {
        channel
            .request_shell(true)
            .await
            .map_err(|error| session.fail(error))?;
        started = confirmed(&mut channel, &mut early)
            .await
            .map_err(|_| session.inner.life.error())?;
    }
    if !started {
        return Err(refused(t!("сервер не запустил оболочку")));
    }

    let (mut read, write) = channel.split();
    let (input_tx, mut input_rx) = mpsc::unbounded_channel();
    let (events_tx, events_rx) = mpsc::channel(OUTPUT_QUEUE);
    let (closing_tx, closing_rx) = watch::channel(false);
    // Resolves on `ShellHandle::close` and when the last handle is dropped.
    let closing = |mut closing: watch::Receiver<bool>| async move {
        let _ = closing.wait_for(|closing| *closing).await;
    };

    let (queue_closing, flush_closing) = (closing(closing_rx.clone()), closing(closing_rx.clone()));
    let writer = runtime().spawn(async move {
        let work = async {
            tokio::pin!(queue_closing);
            loop {
                // The queue goes first: `exit` written before closing is sent.
                let input = tokio::select! {
                    biased;
                    input = input_rx.recv() => input,
                    _ = &mut queue_closing => None,
                };
                let sent = match input {
                    Some(ShellInput::Data(bytes)) => write.data_bytes(bytes).await,
                    Some(ShellInput::Resize(size)) => {
                        write
                            .window_change(size.cols.into(), size.rows.into(), 0, 0)
                            .await
                    }
                    None => return,
                };
                if sent.is_err() {
                    return;
                }
            }
        };
        let too_long = async {
            flush_closing.await;
            tokio::time::sleep(CLOSE_FLUSH).await;
        };
        tokio::select! {
            _ = work => {}
            _ = too_long => {}
        }
        let _ = tokio::time::timeout(CLOSE_FLUSH, write.close()).await;
    });

    let reader_closing = closing(closing_rx);
    runtime().spawn(async move {
        let work = async {
            let mut pending = Some(early).filter(|early| !early.is_empty());
            loop {
                let event = match pending.take() {
                    Some(bytes) => Some(ShellEvent::Output(bytes)),
                    None => match read.wait().await {
                        Some(ChannelMsg::Data { data }) => Some(ShellEvent::Output(data.to_vec())),
                        Some(ChannelMsg::ExtendedData { data, .. }) => {
                            Some(ShellEvent::Output(data.to_vec()))
                        }
                        Some(ChannelMsg::ExitStatus { exit_status }) => Some(ShellEvent::Exit {
                            code: Some(exit_status),
                            signal: None,
                        }),
                        Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                            Some(ShellEvent::Exit {
                                code: None,
                                signal: Some(format!("{signal_name:?}")),
                            })
                        }
                        Some(ChannelMsg::Close) | None => return,
                        Some(_) => None,
                    },
                };
                match event {
                    Some(ShellEvent::Output(bytes)) => {
                        for chunk in bytes.chunks(OUTPUT_CHUNK) {
                            // Waiting here is the backpressure: the channel is not
                            // read, so the server's send window is not refilled.
                            let event = ShellEvent::Output(chunk.to_vec());
                            if events_tx.send(event).await.is_err() {
                                return;
                            }
                        }
                    }
                    Some(event) => {
                        if events_tx.send(event).await.is_err() {
                            return;
                        }
                    }
                    None => {}
                }
            }
        };
        let closed_here = tokio::select! {
            biased;
            _ = reader_closing => true,
            _ = work => false,
        };
        drop(read);
        if closed_here {
            // It sends the rest of the input and closes the channel; without
            // the session the connection would end under it.
            let _ = writer.await;
        } else {
            writer.abort();
        }
        // A lost connection drops the channel a moment before it is reported.
        let life = session.inner.life.clone();
        if !session.is_alive() {
            let _ = tokio::time::timeout(Duration::from_millis(500), life.wait_closed()).await;
        }
        let lost = life.closed().and_then(Result::err);
        // The last event may wait for a reader for ever: the connection must not.
        drop(session);
        let _ = events_tx.send(ShellEvent::Closed(lost)).await;
    });

    Ok(Shell {
        handle: ShellHandle {
            input: input_tx,
            closing: Arc::new(closing_tx),
        },
        events: Events::bounded(events_rx),
    })
}

#[derive(Debug, Clone)]
pub struct ExecOptions {
    pub timeout: Duration,
    /// Limit for stdout and stderr together, in bytes.
    pub max_output: usize,
    pub stdin: Option<Vec<u8>>,
    /// Dropping the task also ends the command on the server, where the server
    /// takes signals. Without it the command goes on with nobody listening.
    pub end_when_dropped: bool,
}

impl Default for ExecOptions {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            max_output: 1024 * 1024,
            stdin: None,
            end_when_dropped: false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: Option<u32>,
    pub signal: Option<String>,
    /// The output hit the limit: the command was stopped and the rest dropped.
    pub truncated: bool,
}

impl ExecOutput {
    pub fn success(&self) -> bool {
        self.exit_code == Some(0) && !self.truncated
    }

    pub fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    pub fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

/// How long a closing connection waits for its commands to be ended.
const END_COMMANDS: Duration = Duration::from_secs(2);

/// Counts a command that ends with its task, until the server is told.
struct Ending(Session);

impl Ending {
    fn new(session: &Session) -> Self {
        session.inner.ending.send_modify(|commands| *commands += 1);
        Self(session.clone())
    }
}

impl Drop for Ending {
    fn drop(&mut self) {
        self.0.inner.ending.send_modify(|commands| *commands -= 1);
    }
}

/// Ends the command of a channel nobody waits for any more.
struct EndOnDrop {
    channel: Arc<ChannelWriteHalf<Msg>>,
    ending: Option<Ending>,
}

impl Drop for EndOnDrop {
    fn drop(&mut self) {
        if let Some(ending) = self.ending.take() {
            let channel = self.channel.clone();
            runtime().spawn(async move {
                let _ = channel.signal(Sig::TERM).await;
                let _ = channel.close().await;
                drop(ending);
            });
        }
    }
}

pub(crate) async fn exec(
    session: &Session,
    command: &str,
    options: ExecOptions,
) -> Result<ExecOutput, SshError> {
    let ending = options.end_when_dropped.then(|| Ending::new(session));
    let (mut answers, channel) = session.open_channel().await?.split();
    let channel = Arc::new(channel);
    let mut unfinished = EndOnDrop {
        channel: channel.clone(),
        ending,
    };
    let timeout = options.timeout;
    let run = async {
        channel.exec(true, command).await?;
        if let Some(stdin) = options.stdin {
            channel.data_bytes(stdin).await?;
        }
        channel.eof().await?;

        let mut output = ExecOutput::default();
        let mut room = options.max_output;
        let mut ended = false;
        let mut closed = false;
        while let Some(message) = answers.wait().await {
            let (data, sink) = match message {
                ChannelMsg::Data { data } => (data, &mut output.stdout),
                ChannelMsg::ExtendedData { data, ext: 1 } => (data, &mut output.stderr),
                ChannelMsg::ExitStatus { exit_status } => {
                    output.exit_code = Some(exit_status);
                    continue;
                }
                ChannelMsg::ExitSignal { signal_name, .. } => {
                    output.signal = Some(format!("{signal_name:?}"));
                    continue;
                }
                ChannelMsg::Failure => return Ok(Err(t!("сервер отказался выполнять команду"))),
                ChannelMsg::Eof => {
                    ended = true;
                    continue;
                }
                ChannelMsg::Close => {
                    closed = true;
                    break;
                }
                _ => continue,
            };
            let take = data.len().min(room);
            sink.extend_from_slice(&data[..take]);
            room -= take;
            if take < data.len() {
                output.truncated = true;
                break;
            }
        }
        Ok::<_, russh::Error>(Ok((output, ended || closed)))
    };
    let result = tokio::time::timeout(timeout, run).await;
    let _ = channel.close().await;
    unfinished.ending = None;
    match result {
        Err(_) => Err(SshError::CommandTimeout(whole_seconds(timeout))),
        Ok(Err(error)) => Err(session.fail(error)),
        Ok(Ok(Err(refused))) => Err(SshError::ChannelRefused(refused.into())),
        Ok(Ok(Ok((output, finished)))) => {
            // The channel vanished mid-command: that is a lost connection.
            if !finished && !output.truncated && output.exit_code.is_none() {
                let life = &session.inner.life;
                let _ = tokio::time::timeout(Duration::from_millis(500), life.wait_closed()).await;
                if let Some(Err(lost)) = life.closed() {
                    return Err(lost);
                }
            }
            Ok(output)
        }
    }
}

/// Seconds for a message, rounded up so that a short limit is not shown as 0.
pub(crate) fn whole_seconds(time: Duration) -> u64 {
    time.as_secs_f64().ceil() as u64
}
