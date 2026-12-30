//! SSH: connecting, shell, commands, SFTP and tunnels, without any UI.
//!
//! The tokio runtime lives here. Callers need none: every operation returns
//! a [`Task`] (await it on any executor, or block with [`Task::wait`]) and
//! every stream of events is an [`Events`] receiver.

mod blocks;
mod connect;
mod docker;
mod error;
mod forward;
mod info;
mod install;
pub mod known_hosts;
mod os;
mod session;
mod sftp;
mod stats;

pub use connect::{
    AuthPrompt, ConnectControl, ConnectEvent, ConnectOptions, Connected, Connecting, HostKeyKind,
    HostKeyPrompt, Jump, JumpHost, LogLine, PromptLine, Saved, SecretKind, SecretPrompt, Stage,
    connect, route,
};
pub use docker::{
    Container, ContainerId, ContainerState, DockerAction, DockerError, ExecFailure, Follow,
    FollowEvent, LOG_LINE, LOG_TAIL, LogReader, LogSince, LogTail, Unit, Usage, clean_text,
    diagnose, exec_command, exec_failure, group, log_command, merge_log, parse_containers,
    parse_usage,
};
// `LogLine` is taken by the log of a connection.
pub use docker::LogLine as ContainerLine;
pub use error::SshError;
pub use forward::{ForwardSpec, Tunnel};
pub use info::{ServerInfo, parse_info};
pub use install::{Installed, install_key};
pub use os::parse_os;
pub use session::{
    ExecOptions, ExecOutput, PtySize, Session, SessionEvent, Shell, ShellEvent, ShellHandle,
    active, active_for,
};
pub use sftp::{
    FileAccess, FileEntry, FileKind, FilePart, Sftp, Transfer, TransferEvent, mode_text,
};
pub use stats::{CpuTime, Disk, Memory, ServerStats, parse_stats};

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::OnceLock;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;

pub(crate) fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("boxfish-ssh")
            .enable_all()
            .build()
            .expect("tokio runtime for SSH")
    })
}

/// A running operation. Await it on any executor or call [`Task::wait`].
/// Dropping it cancels the operation; [`Task::detach`] lets it finish.
#[must_use = "dropping a Task cancels it; call detach() to let it finish"]
pub struct Task<T> {
    result: Option<oneshot::Receiver<Result<T, SshError>>>,
    abort: Option<AbortHandle>,
}

impl<T: Send + 'static> Task<T> {
    pub(crate) fn spawn(work: impl Future<Output = Result<T, SshError>> + Send + 'static) -> Self {
        let (tx, rx) = oneshot::channel();
        let handle = runtime().spawn(async move {
            let _ = tx.send(work.await);
        });
        Self {
            result: Some(rx),
            abort: Some(handle.abort_handle()),
        }
    }

    /// Blocks the calling thread. Must not be called from a tokio runtime.
    pub fn wait(mut self) -> Result<T, SshError> {
        match self.result.take() {
            Some(rx) => rx.blocking_recv().unwrap_or(Err(SshError::Cancelled)),
            None => Err(SshError::Cancelled),
        }
    }

    pub fn cancel(&self) {
        if let Some(abort) = &self.abort {
            abort.abort();
        }
    }

    pub fn detach(mut self) {
        self.abort = None;
    }
}

impl<T> Future for Task<T> {
    type Output = Result<T, SshError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let Some(rx) = self.result.as_mut() else {
            return Poll::Ready(Err(SshError::Cancelled));
        };
        match Pin::new(rx).poll(cx) {
            Poll::Ready(result) => {
                self.result = None;
                Poll::Ready(result.unwrap_or(Err(SshError::Cancelled)))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        if let Some(abort) = self.abort.take() {
            abort.abort();
        }
    }
}

enum Receiver<T> {
    Bounded(mpsc::Receiver<T>),
    Unbounded(mpsc::UnboundedReceiver<T>),
}

/// Events from the core. `None` means the source is gone for good.
pub struct Events<T> {
    receiver: Receiver<T>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvError {
    Timeout,
    Closed,
}

impl<T> Events<T> {
    pub(crate) fn bounded(receiver: mpsc::Receiver<T>) -> Self {
        Self {
            receiver: Receiver::Bounded(receiver),
        }
    }

    pub(crate) fn unbounded(receiver: mpsc::UnboundedReceiver<T>) -> Self {
        Self {
            receiver: Receiver::Unbounded(receiver),
        }
    }

    /// Works on any executor, not only tokio.
    pub async fn recv(&mut self) -> Option<T> {
        match &mut self.receiver {
            Receiver::Bounded(rx) => rx.recv().await,
            Receiver::Unbounded(rx) => rx.recv().await,
        }
    }

    /// `None` when nothing is waiting right now.
    pub fn try_recv(&mut self) -> Option<T> {
        match &mut self.receiver {
            Receiver::Bounded(rx) => rx.try_recv().ok(),
            Receiver::Unbounded(rx) => rx.try_recv().ok(),
        }
    }

    /// Blocks the calling thread. Must not be called from a tokio runtime.
    pub fn recv_blocking(&mut self) -> Option<T> {
        match &mut self.receiver {
            Receiver::Bounded(rx) => rx.blocking_recv(),
            Receiver::Unbounded(rx) => rx.blocking_recv(),
        }
    }

    /// Blocks the calling thread. Must not be called from a tokio runtime.
    pub fn recv_timeout(&mut self, limit: Duration) -> Result<T, RecvError> {
        runtime().block_on(async {
            match tokio::time::timeout(limit, self.recv()).await {
                Ok(Some(event)) => Ok(event),
                Ok(None) => Err(RecvError::Closed),
                Err(_) => Err(RecvError::Timeout),
            }
        })
    }
}

/// A password or passphrase. Never printed by `Debug`.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretText(String);

impl SecretText {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretText(***)")
    }
}

impl From<String> for SecretText {
    fn from(text: String) -> Self {
        Self(text)
    }
}

impl From<&str> for SecretText {
    fn from(text: &str) -> Self {
        Self(text.to_string())
    }
}
