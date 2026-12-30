//! Local tunnels: a port on this computer that leads to the server's side.

use super::SshError;
use super::runtime;
use super::session::Session;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardSpec {
    /// `0` lets the system pick a free port.
    pub local_port: u16,
    /// As seen from the server, for example `127.0.0.1` for its own services.
    pub remote_host: String,
    pub remote_port: u16,
}

/// A running tunnel. It stops when dropped, when [`Tunnel::stop`] is called
/// or when the connection closes.
pub struct Tunnel {
    spec: ForwardSpec,
    local_port: u16,
    task: JoinHandle<()>,
}

impl Tunnel {
    /// The port actually listened on.
    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    pub fn spec(&self) -> &ForwardSpec {
        &self.spec
    }

    pub fn is_running(&self) -> bool {
        !self.task.is_finished()
    }

    /// Frees the port and closes the connections going through the tunnel.
    pub fn stop(&self) {
        self.task.abort();
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) async fn start(session: Session, spec: ForwardSpec) -> Result<Tunnel, SshError> {
    session.check_alive()?;
    // Loopback only: nobody else on the network may use the tunnel.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, spec.local_port))
        .await
        .map_err(|error| match error.kind() {
            ErrorKind::AddrInUse => SshError::PortInUse(spec.local_port),
            _ => SshError::local(error),
        })?;
    let local_port = listener.local_addr().map_err(SshError::local)?.port();

    let target = spec.clone();
    let task = runtime().spawn(async move {
        // Dropping the set on stop closes every connection in it.
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                _ = session.inner.life.wait_closed() => break,
                accepted = listener.accept() => match accepted {
                    Ok((socket, peer)) => {
                        connections.spawn(pipe(session.clone(), socket, peer, target.clone()));
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                },
                Some(_) = connections.join_next() => {}
            }
        }
    });
    Ok(Tunnel {
        spec,
        local_port,
        task,
    })
}

async fn pipe(session: Session, mut socket: TcpStream, peer: SocketAddr, spec: ForwardSpec) {
    let opened = session
        .inner
        .handle
        .channel_open_direct_tcpip(
            spec.remote_host,
            spec.remote_port.into(),
            peer.ip().to_string(),
            peer.port().into(),
        )
        .await;
    // A refused channel simply closes the local connection.
    if let Ok(channel) = opened {
        let mut remote = channel.into_stream();
        let _ = tokio::io::copy_bidirectional(&mut socket, &mut remote).await;
    }
}
