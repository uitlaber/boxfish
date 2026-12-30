//! Saved tunnels and the ones that are on.

use boxfish_core::model::{Host, HostId, Tunnel, new_id, parse_port};
use boxfish_core::ssh::{self, ForwardSpec, Session, SessionEvent};
use boxfish_core::store::Store;
use gpui_kit::*;
use std::collections::HashMap;
use std::rc::Rc;

/// How the application hands out connections.
pub trait Connector: 'static {
    /// A live session to this host, opening one when there is none. Asking
    /// for a password or a host key is the application's business. An error
    /// is a text for the person.
    ///
    /// Must not call back into [`Tunnels`] before returning.
    fn connect(
        &self,
        host: &Host,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Session, String>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelChange {
    /// Adds the tunnel, or replaces the one with the same id.
    Put(Tunnel),
    Delete(String),
}

impl TunnelChange {
    /// Changes the store in memory; save with [`Store::save_tunnels`].
    pub fn apply(&self, store: &mut Store) {
        match self {
            Self::Put(tunnel) => match store.tunnels.iter_mut().find(|t| t.id == tunnel.id) {
                Some(slot) => *slot = tunnel.clone(),
                None => store.tunnels.push(tunnel.clone()),
            },
            Self::Delete(id) => store.tunnels.retain(|t| t.id != *id),
        }
    }
}

/// What to add to "delete this host?": the tunnels that go with it and the
/// hosts that lose their way.
pub fn host_removal_note(store: &Store, host_id: &str) -> Option<String> {
    let quoted = |name: &String| t!("«{}»", name);
    let tunnels = store.tunnels.iter().filter(|t| t.host_id == host_id);
    let tunnels: Vec<String> = tunnels.map(|t| quoted(&t.name)).collect();
    let through = |host: &&Host| host.via.as_deref() == Some(host_id);
    let hosts = store.hosts.iter().filter(through);
    let hosts: Vec<String> = hosts.map(|host| quoted(&host.name)).collect();
    let tunnels = match tunnels.as_slice() {
        [] => None,
        [one] => Some(t!("Туннель {one} тоже удалится.", one = one)),
        many => Some(t!("Туннели {} тоже удалятся.", many.join(", "))),
    };
    let hosts = (!hosts.is_empty()).then(|| {
        t!(
            "Через него подключается {}: там придётся выбрать другой сервер.",
            hosts.join(", ")
        )
    });
    let notes: Vec<String> = tunnels.into_iter().chain(hosts).collect();
    (!notes.is_empty()).then(|| notes.join(" "))
}

/// The page a tunnel leads to, when its server port usually speaks HTTP.
pub fn browser_url(tunnel: &Tunnel, local_port: u16) -> Option<String> {
    let scheme = match tunnel.remote_port {
        443 | 5001 | 8443 | 9443 => "https",
        80 | 81 | 3000 | 4173 | 5000 | 5173 | 5601 | 8000 | 8008 | 8080 | 8081 | 8888 | 9000
        | 9090 | 15672 => "http",
        _ => return None,
    };
    // The tunnel listens on IPv4 only; "localhost" may reach another program.
    Some(format!("{scheme}://127.0.0.1:{local_port}"))
}

/// What the form holds, before it is checked.
#[derive(Debug, Clone, Default)]
pub struct TunnelDraft {
    /// The tunnel being changed; `None` when adding.
    pub id: Option<String>,
    pub name: String,
    pub host_id: Option<HostId>,
    pub local_port: String,
    pub remote_host: String,
    pub remote_port: String,
    pub autostart: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TunnelProblems {
    pub host: Option<&'static str>,
    pub local_port: Option<&'static str>,
    pub remote_host: Option<&'static str>,
    pub remote_port: Option<&'static str>,
}

const BAD_PORT: &str = mark!("Порт: число от 1 до 65535");

impl TunnelDraft {
    pub fn check(&self) -> Result<Tunnel, TunnelProblems> {
        let mut problems = TunnelProblems::default();
        let local_port = parse_port(&self.local_port);
        let remote_port = parse_port(&self.remote_port);
        if local_port.is_none() {
            problems.local_port = Some(boxfish_lang::get(BAD_PORT));
        }
        if remote_port.is_none() {
            problems.remote_port = Some(boxfish_lang::get(BAD_PORT));
        }
        let mut remote_host = self.remote_host.trim();
        // An IPv6 address is often written in brackets.
        if let Some(inner) = remote_host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
        {
            remote_host = inner;
        }
        if remote_host.is_empty() {
            problems.remote_host = Some(t!("Укажи адрес, например localhost"));
        } else if remote_host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '/' | '@'))
            || remote_host.matches(':').count() == 1
        {
            problems.remote_host = Some(t!("Только имя или IP-адрес, порт укажи отдельно"));
        }
        if self.host_id.is_none() {
            problems.host = Some(t!("Выбери хост"));
        }
        match (local_port, remote_port, &self.host_id) {
            (Some(local_port), Some(remote_port), Some(host_id))
                if problems == TunnelProblems::default() =>
            {
                let name = match self.name.trim() {
                    "" => format!("{remote_host}:{remote_port}"),
                    name => name.to_string(),
                };
                Ok(Tunnel {
                    id: self.id.clone().unwrap_or_else(new_id),
                    name,
                    host_id: host_id.clone(),
                    local_port,
                    remote_host: remote_host.to_string(),
                    remote_port,
                    autostart: self.autostart,
                })
            }
            _ => Err(problems),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TunnelState {
    #[default]
    Off,
    Connecting,
    Working {
        local_port: u16,
    },
    Failed(String),
}

#[derive(Default)]
struct Running {
    state: TunnelState,
    /// Dropping it frees the port.
    forward: Option<ssh::Tunnel>,
    /// Connecting, then watching the connection.
    task: Option<gpui_kit::Task<()>>,
}

/// Every saved tunnel and its state. Lives as long as the application: the
/// page may come and go.
pub struct Tunnels {
    connector: Rc<dyn Connector>,
    tunnels: Vec<Tunnel>,
    hosts: Vec<Host>,
    running: HashMap<String, Running>,
}

impl Tunnels {
    pub fn new(connector: Rc<dyn Connector>, store: &Store, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            connector,
            tunnels: Vec::new(),
            hosts: Vec::new(),
            running: HashMap::new(),
        };
        this.set_data(store, cx);
        this
    }

    /// Takes a fresh copy of the hosts and tunnels. A tunnel that was changed
    /// or deleted, or whose host now points elsewhere, is turned off.
    pub fn set_data(&mut self, store: &Store, cx: &mut Context<Self>) {
        let target = |hosts: &[Host], tunnel: &Tunnel| {
            let host = hosts.iter().find(|h| h.id == tunnel.host_id)?;
            Some((
                host.address.trim().to_string(),
                host.port,
                host.user.trim().to_string(),
            ))
        };
        let stale: Vec<String> = self
            .running
            .keys()
            .filter(|id| {
                let old = self.tunnels.iter().find(|t| t.id == **id);
                let new = store.tunnels.iter().find(|t| t.id == **id);
                let (Some(old), Some(new)) = (old, new) else {
                    return true;
                };
                // A new name or autostart does not touch what is running.
                old.host_id != new.host_id
                    || old.local_port != new.local_port
                    || old.remote_host != new.remote_host
                    || old.remote_port != new.remote_port
                    || target(&self.hosts, old) != target(&store.hosts, new)
            })
            .cloned()
            .collect();
        for id in stale {
            self.running.remove(&id);
        }
        self.tunnels = store.tunnels.clone();
        self.hosts = store.hosts.clone();
        cx.notify();
    }

    pub fn list(&self) -> &[Tunnel] {
        &self.tunnels
    }

    pub fn hosts(&self) -> &[Host] {
        &self.hosts
    }

    pub fn host(&self, id: &str) -> Option<&Host> {
        self.hosts.iter().find(|h| h.id == id)
    }

    pub fn state(&self, id: &str) -> TunnelState {
        self.running
            .get(id)
            .map(|r| r.state.clone())
            .unwrap_or_default()
    }

    /// Whether it is on or on its way.
    pub fn is_on(&self, id: &str) -> bool {
        matches!(
            self.state(id),
            TunnelState::Connecting | TunnelState::Working { .. }
        )
    }

    pub fn toggle(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        match self.is_on(id) {
            true => self.turn_off(id, cx),
            false => self.turn_on(id, window, cx),
        }
    }

    pub fn turn_off(&mut self, id: &str, cx: &mut Context<Self>) {
        self.running.remove(id);
        cx.notify();
    }

    /// Asks the application for a connection and opens the port.
    pub fn turn_on(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_on(id) {
            return;
        }
        let Some(tunnel) = self.tunnels.iter().find(|t| t.id == id).cloned() else {
            return;
        };
        let Some(host) = self.host(&tunnel.host_id).cloned() else {
            return self.fail(id, t!("Хост этого туннеля удалён").into(), cx);
        };
        let connecting = self.connector.connect(&host, window, cx);
        let task = cx.spawn(async move |this, cx| {
            let session = connecting.await;
            let _ = this.update(cx, |this, cx| match session {
                Ok(session) => this.forward(tunnel, session, cx),
                Err(message) => this.fail(&tunnel.id, message, cx),
            });
        });
        self.running.insert(
            id.to_string(),
            Running {
                state: TunnelState::Connecting,
                forward: None,
                task: Some(task),
            },
        );
        cx.notify();
    }

    /// Turns on the `autostart` tunnels of a host somebody has just connected
    /// to. Never opens a connection by itself.
    pub fn host_connected(&mut self, session: &Session, cx: &mut Context<Self>) {
        let Some(host) = self.host(session.host_id()) else {
            return;
        };
        if !session.matches(host) {
            return;
        }
        let wanted: Vec<Tunnel> = self
            .tunnels
            .iter()
            .filter(|t| t.autostart && t.host_id == host.id && !self.is_on(&t.id))
            .cloned()
            .collect();
        for tunnel in wanted {
            self.running.insert(
                tunnel.id.clone(),
                Running {
                    state: TunnelState::Connecting,
                    ..Running::default()
                },
            );
            self.forward(tunnel, session.clone(), cx);
        }
        cx.notify();
    }

    fn fail(&mut self, id: &str, message: String, cx: &mut Context<Self>) {
        self.running.insert(
            id.to_string(),
            Running {
                state: TunnelState::Failed(message),
                ..Running::default()
            },
        );
        cx.notify();
    }

    fn forward(&mut self, tunnel: Tunnel, session: Session, cx: &mut Context<Self>) {
        // The host may have been edited while the connection was being made.
        let matches = self
            .host(&tunnel.host_id)
            .is_some_and(|host| session.matches(host));
        if !matches {
            let message = t!("Это соединение ведёт на другой сервер. Переподключись к хосту");
            return self.fail(&tunnel.id, message.into(), cx);
        }
        let opening = session.forward_local(ForwardSpec {
            local_port: tunnel.local_port,
            remote_host: tunnel.remote_host.clone(),
            remote_port: tunnel.remote_port,
        });
        let id = tunnel.id.clone();
        let task = cx.spawn(async move |this, cx| {
            let opened = opening.await;
            let mut events = session.subscribe();
            let watching = this.update(cx, |this, cx| {
                let Some(running) = this.running.get_mut(&id) else {
                    return false;
                };
                match opened {
                    Ok(forward) => {
                        running.state = TunnelState::Working {
                            local_port: forward.local_port(),
                        };
                        running.forward = Some(forward);
                        cx.notify();
                        true
                    }
                    Err(error) => {
                        running.state = TunnelState::Failed(error.to_string());
                        cx.notify();
                        false
                    }
                }
            });
            // Not holding the session here: the forward keeps it alive.
            drop(session);
            if !watching.unwrap_or(false) {
                return;
            }
            let lost = loop {
                match events.recv().await {
                    Some(SessionEvent::Closed(error)) => break error,
                    Some(SessionEvent::Os(_)) => {}
                    None => break None,
                }
            };
            let _ = this.update(cx, |this, cx| match lost {
                Some(error) => this.fail(&id, error.to_string(), cx),
                // Closed on purpose, from this side.
                None => this.turn_off(&id, cx),
            });
        });
        if let Some(running) = self.running.get_mut(&tunnel.id) {
            running.task = Some(task);
        }
    }
}
