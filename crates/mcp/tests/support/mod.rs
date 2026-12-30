//! A window stand-in: hosts in memory, an SSH server inside the process and
//! agents that are real `rmcp` clients.

#![allow(dead_code)]

#[path = "../../../core/tests/common/mod.rs"]
pub mod common;

use boxfish_core::model::{AgentAccess, AuthMethod, Host};
use boxfish_core::secrets::Secret;
use boxfish_core::ssh::{ConnectOptions, Saved, Session, known_hosts};
use boxfish_mcp::{
    Broker, BrokerConfig, Clock, Closing, ConnectQuestion, Event, Events, Limits, Request,
    RequestId, TerminalSnapshot, Workspace,
};
use common::{
    ServerOptions, TestServer, USER,
    store::{FakeStore, Mood},
};
use rmcp::ServiceExt;
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, ClientCapabilities, ClientConfig, ClientRequest,
    Implementation,
};
use rmcp::service::{Peer, PeerRequestOptions, RequestHandle, RoleClient, RunningService};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

pub const PASSWORD: &str = "correct horse";
pub const WAIT: Duration = Duration::from_secs(20);

pub struct Desk {
    pub hosts: Mutex<Vec<Host>>,
    pub password: Mutex<Option<String>>,
    /// The store of saved secrets, in place of `password`.
    pub store: Mutex<Option<Arc<FakeStore>>>,
    /// Host id to the terminal's server and text.
    pub terminals: Mutex<HashMap<String, (String, String)>>,
    /// Connections the window itself holds, by host id.
    pub sessions: Mutex<HashMap<String, Session>>,
    dir: PathBuf,
}

impl Desk {
    /// `dir` holds `known_hosts` and the `ssh` folder.
    pub fn at(dir: PathBuf) -> Self {
        Self {
            hosts: Mutex::new(Vec::new()),
            password: Mutex::new(Some(PASSWORD.into())),
            store: Mutex::new(None),
            terminals: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            dir,
        }
    }
}

impl Workspace for Desk {
    fn hosts(&self) -> Vec<Host> {
        self.hosts.lock().unwrap().clone()
    }

    /// Keeps away from the real `~/.ssh`, the SSH agent and saved secrets.
    fn connect_options(&self, _host: &Host) -> ConnectOptions {
        let store = self.store.lock().unwrap().clone();
        let password = self.password.lock().unwrap().clone();
        ConnectOptions {
            password: password.filter(|_| store.is_none()).map(Into::into),
            saved: store.map(|store| Saved {
                store,
                skip: None,
                patience: None,
            }),
            known_hosts: Some(self.dir.join("known_hosts")),
            ssh_dir: Some(self.dir.join("ssh")),
            use_agent: false,
            detect_os: false,
            timeout: Duration::from_secs(10),
            ..ConnectOptions::default()
        }
    }

    fn session(&self, host: &Host) -> Option<Session> {
        let own = self.sessions.lock().unwrap().get(&host.id).cloned();
        own.or_else(|| boxfish_core::ssh::active_for(host))
    }

    fn terminal(&self, host_id: &str) -> Option<TerminalSnapshot> {
        let (target, text) = self.terminals.lock().unwrap().get(host_id)?.clone();
        Some(TerminalSnapshot { target, text })
    }
}

/// The clocks of the broker: the real ones, until a test moves them.
#[derive(Clone, Default)]
pub struct Hands(Arc<Mutex<(Duration, i64)>>);

impl Hands {
    pub fn clock(&self) -> Clock {
        let hands = self.0.clone();
        Clock::new(move || {
            let (steady, wall) = *hands.lock().unwrap();
            let moved = Duration::from_secs(wall.unsigned_abs());
            let now = SystemTime::now();
            let wall = match wall < 0 {
                true => now - moved,
                false => now + moved,
            };
            (Instant::now() + steady, wall)
        })
    }

    /// Time passes with the computer awake.
    pub fn pass(&self, seconds: u64) {
        let mut hands = self.0.lock().unwrap();
        hands.0 += Duration::from_secs(seconds);
        hands.1 += seconds as i64;
    }

    /// Only the clock on the wall moves: the computer slept, or somebody set
    /// the clock.
    pub fn wall(&self, seconds: i64) {
        self.0.lock().unwrap().1 += seconds;
    }
}

pub struct Lab {
    pub hands: Hands,
    pub broker: Broker,
    pub desk: Arc<Desk>,
    pub server: TestServer,
    pub dir: tempfile::TempDir,
    limits: Limits,
    runtime: tokio::runtime::Runtime,
}

impl Lab {
    pub fn new() -> Self {
        Self::with(ServerOptions::default(), Limits::default())
    }

    pub fn with(options: ServerOptions, limits: Limits) -> Self {
        Self::prepared(options, limits, |_, _| {})
    }

    /// `before` runs when the folders exist but the broker does not yet.
    pub fn prepared(
        options: ServerOptions,
        limits: Limits,
        before: impl FnOnce(&Desk, &TestServer),
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("ssh")).unwrap();
        std::fs::create_dir(dir.path().join("data")).unwrap();
        let server = TestServer::start(options);
        let desk = Arc::new(Desk::at(dir.path().to_path_buf()));
        before(&desk, &server);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let hands = Hands::default();
        let config = BrokerConfig {
            dir: Some(dir.path().join("data")),
            limits: limits.clone(),
            clock: hands.clock(),
        };
        Self {
            hands,
            broker: Broker::new(desk.clone(), config),
            desk,
            server,
            dir,
            limits,
            runtime,
        }
    }

    /// A second broker over the same folder, as after a restart.
    pub fn reopen(&self) -> Broker {
        let config = BrokerConfig {
            dir: Some(self.data_dir()),
            limits: self.limits.clone(),
            clock: self.hands.clock(),
        };
        Broker::new(self.desk.clone(), config)
    }

    pub fn data_dir(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    pub fn run<T>(&self, test: impl Future<Output = T>) -> T {
        self.runtime.block_on(test)
    }

    /// Records the server's key as already trusted.
    pub fn trust(&self) {
        self.trust_server(&self.server);
    }

    pub fn trust_server(&self, server: &TestServer) {
        let key = server.state.options.host_keys[0].public_key();
        let path = self.dir.path().join("known_hosts");
        known_hosts::learn(&path, "127.0.0.1", server.port, key).unwrap();
    }

    /// A terminal the window has open for the host as it is right now.
    pub fn open_terminal(&self, host: &Host, text: &str) {
        let opened = (host.target(), text.to_string());
        let mut terminals = self.desk.terminals.lock().unwrap();
        terminals.insert(host.id.clone(), opened);
    }

    pub fn host(&self, name: &str, access: AgentAccess) -> Host {
        let mut host = Host::new(name, "127.0.0.1");
        host.port = self.server.port;
        host.user = USER.into();
        host.auth = AuthMethod::Password;
        host.set_agent_access(access);
        host
    }

    /// Adds a host that points at the test server.
    pub fn add(&self, name: &str, access: AgentAccess) -> Host {
        let host = self.host(name, access);
        self.desk.hosts.lock().unwrap().push(host.clone());
        host
    }

    /// From now on passwords come from a store in this mood; it has the one
    /// of each of these hosts.
    pub fn keep_in_store(&self, mood: Mood, hosts: &[&Host]) -> Arc<FakeStore> {
        let store = hosts.iter().fold(FakeStore::new(mood), |store, host| {
            store.with(&host.id, Secret::Password, PASSWORD)
        });
        *self.desk.store.lock().unwrap() = Some(store.clone());
        store
    }

    pub fn edit(&self, id: &str, change: impl FnOnce(&mut Host)) {
        let mut hosts = self.desk.hosts.lock().unwrap();
        change(hosts.iter_mut().find(|host| host.id == id).unwrap());
    }

    pub fn file(&self, path: &str) -> Option<Vec<u8>> {
        let fs = self.server.state.fs.lock().unwrap();
        fs.file(path).map(<[u8]>::to_vec)
    }

    pub fn put(&self, path: &str, data: &[u8]) {
        self.server.state.fs.lock().unwrap().add_file(path, data);
    }

    /// An agent connected straight to the broker, without the relay.
    pub async fn agent(&self, name: &str) -> Agent {
        self.agent_of(&self.broker, name).await
    }

    pub async fn agent_of(&self, broker: &Broker, name: &str) -> Agent {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        broker.serve_stream(theirs);
        Agent::over(name, ours).await
    }
}

pub fn client(name: &str) -> ClientConfig {
    ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new(name, "1.0"),
    )
}

pub struct Reply {
    pub failed: bool,
    pub text: String,
}

impl Reply {
    pub fn json(&self) -> Value {
        assert!(!self.failed, "the call failed: {}", self.text);
        serde_json::from_str(&self.text).unwrap()
    }

    /// The error text of a failed call.
    pub fn error(&self) -> &str {
        assert!(self.failed, "the call succeeded: {}", self.text);
        &self.text
    }
}

pub struct Agent {
    pub peer: Peer<RoleClient>,
    running: RunningService<RoleClient, ClientConfig>,
}

impl Agent {
    pub async fn over<T, E, A>(name: &str, transport: T) -> Self
    where
        T: rmcp::transport::IntoTransport<RoleClient, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        let running = within(client(name).serve(transport)).await.unwrap();
        Self {
            peer: running.peer().clone(),
            running,
        }
    }

    pub async fn call(&self, tool: &'static str, arguments: Value) -> Reply {
        call(&self.peer, tool, arguments).await
    }

    /// Starts a call and returns at once; the reply comes from the handle.
    pub fn start(&self, tool: &'static str, arguments: Value) -> tokio::task::JoinHandle<Reply> {
        let peer = self.peer.clone();
        tokio::spawn(async move { call(&peer, tool, arguments).await })
    }

    /// Starts a call the agent can withdraw, as it does when it is tired of
    /// waiting.
    pub async fn withdrawable(
        &self,
        tool: &'static str,
        arguments: Value,
    ) -> RequestHandle<RoleClient> {
        let Value::Object(arguments) = arguments else {
            panic!("arguments must be an object");
        };
        let params = CallToolRequestParams::new(tool).with_arguments(arguments);
        let request = ClientRequest::CallToolRequest(CallToolRequest::new(params));
        let options = PeerRequestOptions::no_options();
        let sent = self.peer.send_cancellable_request(request, options);
        within(sent).await.unwrap()
    }

    pub async fn hang_up(self) {
        let _ = self.running.cancel().await;
    }
}

pub async fn call(peer: &Peer<RoleClient>, tool: &'static str, arguments: Value) -> Reply {
    let Value::Object(arguments) = arguments else {
        panic!("arguments must be an object");
    };
    let params = CallToolRequestParams::new(tool).with_arguments(arguments);
    let result = within(peer.call_tool(params)).await.unwrap();
    let text = result
        .content
        .iter()
        .filter_map(|block| block.as_text())
        .map(|text| text.text.as_str())
        .collect::<String>();
    Reply {
        failed: result.is_error == Some(true),
        text,
    }
}

pub async fn within<T>(work: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, work)
        .await
        .expect("timed out waiting")
}

async fn next<T>(events: &mut Events, mut pick: impl FnMut(Event) -> Option<T>) -> T {
    within(async {
        loop {
            let event = events.recv().await.expect("the broker is gone");
            if let Some(found) = pick(event) {
                return found;
            }
        }
    })
    .await
}

/// The next request put to the person.
pub async fn requested(events: &mut Events) -> Request {
    next(events, |event| match event {
        Event::Requested(request) => Some(*request),
        _ => None,
    })
    .await
}

pub async fn closed(events: &mut Events) -> (RequestId, Closing) {
    next(events, |event| match event {
        Event::RequestClosed { id, how } => Some((id, how)),
        _ => None,
    })
    .await
}

pub async fn question(events: &mut Events) -> ConnectQuestion {
    next(events, |event| match event {
        Event::ConnectQuestion(question) => Some(*question),
        _ => None,
    })
    .await
}

/// Everything that has arrived so far.
pub fn drain(events: &mut Events) -> Vec<Event> {
    std::iter::from_fn(|| events.try_recv()).collect()
}

pub fn asked(events: &[Event]) -> usize {
    events
        .iter()
        .filter(|event| matches!(event, Event::Requested(_)))
        .count()
}
