//! The gatekeeper between agents and servers. Every rule about what an
//! agent may do is enforced here, on the window's side.

use crate::docker;
use crate::journal::{self, Journal};
use crate::ops;
use crate::replies::Replies;
use crate::reveal::{reveal, reveal_content};
use crate::runtime;
use crate::types::*;
use boxfish_core::model::{AgentAccess, Environment, Host};
use boxfish_core::ssh::{
    self, ConnectEvent, Container, DockerAction, LogSince, Session, SshError, log_command,
};
use boxfish_core::variables::{self, BadValue, FillError};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// A tool call, already parsed.
pub(crate) enum Call {
    ListHosts,
    ListSnippets { host: String },
    Act(Act),
}

pub(crate) struct Act {
    pub tool: &'static str,
    pub host: String,
    pub what: What,
    pub reason: String,
    /// The agent's words about itself, see [`Request::role`].
    pub role: String,
    /// Passed by the relay, see [`Request::project`].
    pub project: String,
}

pub(crate) enum What {
    Command {
        command: String,
        timeout: Option<u64>,
    },
    Snippet {
        wanted: String,
        /// For the variables of its command.
        values: BTreeMap<String, String>,
    },
    ListDir(String),
    ReadFile(String),
    WriteFile {
        path: String,
        content: String,
    },
    Terminal,
    ServerInfo,
    DockerList,
    DockerLogs {
        container: String,
        tail: usize,
        since: Option<LogSince>,
        contains: Option<String>,
    },
    DockerAction {
        container: String,
        action: DockerAction,
    },
}

impl What {
    /// The container the agent named: it is looked up before anything else.
    fn container(&self) -> Option<&str> {
        match self {
            What::DockerLogs { container, .. } | What::DockerAction { container, .. } => {
                Some(container)
            }
            _ => None,
        }
    }
}

/// A host as a call found it: where a connection for it must lead.
struct Place {
    agent: AgentInfo,
    host_id: String,
    host_name: String,
    host_target: String,
    /// The host as the agent named it, for the refusal.
    wanted: String,
}

impl Place {
    fn of(request: &Request, act: &Act) -> Self {
        Self {
            agent: request.agent.clone(),
            host_id: request.host_id.clone(),
            host_name: request.host_name.clone(),
            host_target: request.host_target.clone(),
            wanted: act.host.clone(),
        }
    }
}

/// A container and the host it was found on.
struct Found {
    host_id: String,
    host_target: String,
    container: Container,
}

/// What the journal says a line was about.
struct About<'a> {
    host_id: &'a str,
    host_name: &'a str,
    subject: &'a str,
}

impl<'a> About<'a> {
    fn request(request: &'a Request) -> Self {
        Self {
            host_id: &request.host_id,
            host_name: &request.host_name,
            subject: &request.shown.text,
        }
    }
}

/// Why a call did not happen. `message` goes to the agent (English, no
/// secrets), `detail` to the journal (for the person).
#[derive(Debug)]
pub(crate) struct Refusal {
    pub outcome: Outcome,
    pub message: String,
    pub detail: String,
    /// What the phone is told instead of the plain outcome.
    end: Option<Finish>,
}

impl Refusal {
    pub(crate) fn new(outcome: Outcome, message: impl Into<String>, detail: &str) -> Self {
        Self {
            outcome,
            message: message.into(),
            detail: detail.into(),
            end: None,
        }
    }

    /// The same words for a hidden host and for one that does not exist.
    fn not_found(wanted: &str) -> Self {
        Self::new(
            Outcome::Refused,
            format!("Host not found: {wanted}"),
            t!("хост не найден или скрыт от агентов"),
        )
    }

    fn stopped() -> Self {
        Self::new(
            Outcome::Stopped,
            "The user has stopped all agent activity in Boxfish. Do not retry until the user resumes it.",
            t!("остановлено пользователем"),
        )
    }

    fn cancelled() -> Self {
        Self::new(Outcome::Cancelled, "Cancelled", t!("агент отменил запрос"))
    }

    fn gone() -> Self {
        Self::new(
            Outcome::Cancelled,
            "Agent disconnected",
            t!("агент отключился"),
        )
    }

    /// The temporary permission a call relied on is no more.
    fn pass_over() -> Self {
        Self::new(
            Outcome::Refused,
            "What let this action run without a question has ended. Send the request again.",
            t!("временное разрешение кончилось"),
        )
    }

    /// The person took it back while the action was running.
    fn taken_back() -> Self {
        Self {
            end: Some(Finish::TakenBack),
            ..Self::new(
                Outcome::Stopped,
                "The user cut this action short. It may have been done in part. Do not retry it \
                 unless the user asks.",
                t!("прервано кнопкой «Забрать»"),
            )
        }
    }

    fn changed() -> Self {
        Self::new(
            Outcome::Refused,
            "The host or its permissions changed while the request was waiting. Send the request again.",
            t!("хост или его права изменились после запроса"),
        )
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::new(Outcome::Refused, message, t!("неверный запрос"))
    }

    /// Never passes on key paths, local paths or anything else from the
    /// error text that the agent must not learn.
    pub(crate) fn ssh(error: &SshError) -> Self {
        use SshError::*;
        let mut root = error;
        while let Jump { error, .. } = root {
            root = error;
        }
        let end = match root {
            StoreSilent(_) => Some(Finish::StoreSilent),
            StoreRefused => Some(Finish::StoreRefused),
            _ => None,
        };
        let message = match error {
            Jump { error, .. } => {
                let inner = Self::ssh(error).message;
                format!("On the way through another host of the user: {inner}")
            }
            NoJump => {
                "The host is reached through another one that is not set up. Only the user can \
                fix this in Boxfish."
                    .into()
            }
            NotFound(path) => format!("No such file or directory: {path}"),
            PermissionDenied(path) => format!("Permission denied: {path}"),
            TooLarge { size, limit } => {
                format!("File is too large: {size} bytes, the limit is {limit} bytes")
            }
            CommandTimeout(seconds) => {
                format!("The command did not finish in {seconds} s and was stopped")
            }
            Timeout(seconds) => format!("The server did not answer in {seconds} s"),
            Cancelled => "Cancelled".into(),
            HostNotFound(_) | ConnectionRefused(_) | Unreachable(..) => {
                "The server is unreachable".into()
            }
            HostKeyChanged { .. } => "The server's host key has changed, so Boxfish refused to \
                connect. Only the user can resolve this."
                .into(),
            HostKeyRejected => "The user did not confirm the server's host key".into(),
            HostKeyRevoked { .. } => "The server's host key is marked as revoked on the user's \
                computer, so Boxfish refused to connect. Only the user can resolve this."
                .into(),
            HostCertificateUnsupported => "The server presented a host certificate, which \
                Boxfish does not verify, so it refused to connect. Only the user can resolve \
                this."
                .into(),
            KnownHosts(_) => "Boxfish could not read or update the user's known_hosts file, so \
                it did not connect. Only the user can fix this."
                .into(),
            WouldOverwriteInPlace(path) => format!(
                "{path} cannot be replaced safely: a temporary file cannot be created next to \
                 it, or its owner cannot be kept. Boxfish did not write anything. Do not try \
                 another way to write this file; only the user can decide to overwrite it in \
                 place."
            ),
            WrongPassword
            | PasswordNotAllowed(_)
            | KeyNotAllowed(_)
            | KeyRejected
            | NoKeys
            | KeyNotFound(_)
            | KeyEncrypted(_)
            | WrongPassphrase(_)
            | KeyUnreadable(..)
            | KeptKeyGone
            | KeyNeedsMore
            | AuthFailed => "Sign-in to the server failed. Only the user can fix the host's \
                sign-in settings in Boxfish."
                .into(),
            StoreSilent(seconds) if cfg!(target_os = "macos") => format!(
                "Nothing was run. The user's computer asks whether Boxfish may use the saved \
                 password of this host (on a Mac the keychain does), and nobody answered in \
                 {seconds} s. Only the user can answer, at that computer. Ask them before you \
                 send the request again."
            ),
            StoreSilent(seconds) => format!(
                "Nothing was run. The password store of the user's computer did not answer in \
                 {seconds} s, so there is no saved password. Only the user can sort this out, at \
                 that computer. Ask them before you send the request again."
            ),
            StoreRefused if !cfg!(target_os = "macos") => "Nothing was run. The password store \
                of the user's computer did not let Boxfish use the saved password of this host. \
                Only the user can sort this out, at that computer. Ask them before you send the \
                request again."
                .into(),
            StoreRefused => "Nothing was run. The user's computer did not let Boxfish use the \
                saved password of this host (on a Mac the keychain asks about it). Only the user \
                can allow it, at that computer. Ask them before you send the request again."
                .into(),
            Disconnected(_) => "The connection to the server was lost".into(),
            ChannelRefused(_) => "The server refused to open a channel".into(),
            _ => "The SSH operation failed. Details are in the Boxfish journal.".into(),
        };
        Self {
            end,
            ..Self::new(Outcome::Failed, message, &error.to_string())
        }
    }
}

/// Why an action may run without a person's click on this very request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Grant {
    /// The person approved this request.
    Human,
    /// The host allows agents, or an "always allow" rule matches.
    Standing,
    /// The person let this agent do everything on this host for a while.
    Pass(PassId),
}

/// How a call got through the gate.
enum Entry {
    /// See [`Grant::Standing`].
    Standing(Leave),
    Pass(PassId),
    /// It waits for the person.
    Asked(oneshot::Receiver<Closing>),
}

/// A temporary permission. It is never written to disk: closing Boxfish ends
/// it.
struct Lease {
    /// The connection it was given to. The name is there for the person only.
    agent: AgentInfo,
    host_id: String,
    host_name: String,
    host_target: String,
    /// See [`way`].
    way: Vec<String>,
    term: Duration,
    /// How much of the term is gone, and when that was counted.
    spent: Duration,
    seen: (Instant, SystemTime),
    /// "Take back" cuts short what runs by it.
    taken: CancellationToken,
}

impl Lease {
    /// What is left at this moment; zero means it is over. Between two looks
    /// the clock that moved more counts: one of them may stand while the
    /// computer sleeps, and the other may be put back.
    fn left(&mut self, now: (Instant, SystemTime)) -> Duration {
        let steady = now.0.saturating_duration_since(self.seen.0);
        let wall = now.1.duration_since(self.seen.1).unwrap_or_default();
        self.spent = self.spent.saturating_add(steady.max(wall));
        self.seen = now;
        self.term.saturating_sub(self.spent)
    }

    /// Whether it is for this host as the host is now.
    fn is_for(&self, host: &Host, hosts: &[Host]) -> bool {
        self.host_id == host.id
            && self.host_target == host.target()
            && is_production(host)
            && self.way == way(host, hosts)
    }
}

/// Why a temporary permission is over, for the journal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ending {
    TakenBack,
    Expired,
    AgentGone,
    Stopped,
    HostGone,
    HostChanged,
}

impl Ending {
    fn text(self) -> &'static str {
        match self {
            Ending::TakenBack => t!("забрано тобой"),
            Ending::Expired => t!("вышел срок"),
            Ending::AgentGone => t!("агент отключился"),
            Ending::Stopped => t!("остановлено тобой"),
            Ending::HostGone => t!("хост удалён или скрыт"),
            Ending::HostChanged => t!("хост изменился"),
        }
    }
}

struct Agent {
    info: AgentInfo,
    announced: bool,
    gone: CancellationToken,
}

struct Pending {
    request: Arc<Request>,
    decide: oneshot::Sender<Closing>,
    /// When the wait ends.
    until: Instant,
    /// The phone has tapped "allow" once and was asked to say it again.
    armed: bool,
}

struct Question {
    ask: ConnectAsk,
    answer: oneshot::Sender<ConnectAnswer>,
}

struct Held {
    session: Session,
    used: Instant,
}

struct State {
    stopped: bool,
    /// See [`Broker::require_person`].
    person: bool,
    /// The [`PhoneDesk`] has been handed out.
    phone_taken: bool,
    /// Requests decided from the phone, for their line of the journal.
    by_phone: HashSet<RequestId>,
    next_id: u64,
    agents: HashMap<AgentId, Agent>,
    pending: BTreeMap<RequestId, Pending>,
    questions: HashMap<QuestionId, Question>,
    running: HashMap<u64, CancellationToken>,
    rules: Vec<Rule>,
    /// Temporary permissions. One that has run out may still be here for a
    /// moment: whoever relies on it asks [`Lease::left`].
    passes: BTreeMap<PassId, Lease>,
    listeners: Vec<mpsc::UnboundedSender<Event>>,
    /// Connections the broker opened itself.
    held: HashMap<String, Held>,
    /// When calls that need no permission came, by host and kind.
    recent: HashMap<(String, &'static str), VecDeque<Instant>>,
}

impl State {
    fn emit(&mut self, event: Event) {
        self.listeners
            .retain(|listener| listener.send(event.clone()).is_ok());
    }

    fn next(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Counts one more call of this kind on the host, unless there were `most`
    /// of them in the last minute.
    fn take(&mut self, host_id: &str, kind: &'static str, most: usize) -> Result<(), Refusal> {
        let times = self.recent.entry((host_id.to_string(), kind)).or_default();
        let now = Instant::now();
        while times
            .front()
            .is_some_and(|at| now.duration_since(*at) >= Duration::from_secs(60))
        {
            times.pop_front();
        }
        if times.len() >= most {
            return Err(Refusal::new(
                Outcome::Refused,
                format!(
                    "{kind} was called too often on this host: at most {most} times a minute. \
                     Wait before calling it again."
                ),
                t!("слишком частые запросы к серверу"),
            ));
        }
        times.push_back(now);
        Ok(())
    }

    /// What lets the request run without the person's click on it, if
    /// anything does.
    fn standing(&self, host: &Host, request: &Request) -> Option<Leave> {
        let action = request.action;
        if action.changes_a_container() {
            return None;
        }
        if action.is_probe() {
            return Some(Leave::Probe);
        }
        if access_of(host) == AgentAccess::Allow {
            return Some(Leave::Host);
        }
        // On production a rule means nothing, even one left in the file.
        let ruled =
            !is_production(host) && self.rule_matches(&host.id, action, request.rule_subject());
        ruled.then_some(Leave::Rule)
    }

    /// The temporary permission this agent has on this host right now.
    fn pass_of(
        &mut self,
        agent: AgentId,
        host: &Host,
        hosts: &[Host],
        now: (Instant, SystemTime),
    ) -> Option<PassId> {
        self.passes.iter_mut().find_map(|(id, lease)| {
            let holds =
                lease.agent.id == agent && lease.is_for(host, hosts) && !lease.left(now).is_zero();
            holds.then_some(*id)
        })
    }

    fn rule_matches(&self, host_id: &str, action: Action, subject: &str) -> bool {
        action.can_be_remembered()
            && self.rules.iter().any(|rule| {
                rule.host_id == host_id && rule.action == action && rule.subject == subject
            })
    }
}

pub(crate) struct Inner {
    workspace: Arc<dyn Workspace>,
    pub(crate) config: BrokerConfig,
    state: Mutex<State>,
    journal: Journal,
    replies: Replies,
    /// One connection to a host at a time, by host id.
    connecting: Mutex<HashMap<String, Arc<tokio::sync::Mutex<StoreFailed>>>>,
}

/// When the store of secrets last failed a connection to the host.
type StoreFailed = Option<(Instant, SshError)>;

/// The access broker. Clones share one state.
#[derive(Clone)]
pub struct Broker {
    pub(crate) inner: Arc<Inner>,
}

/// Agents known to wait for a tool call far longer than the usual wait: only
/// for them is it safe to keep a request for longer. Codex gives a call up
/// after 300 seconds, and an answer after that would run what nobody waits
/// for.
const WAITS_LONG: [&str; 1] = ["claude-code"];

/// Why a snippet cannot be finished, for the agent. A value is never repeated:
/// it may be a secret.
fn unfilled(error: FillError) -> String {
    let name = |name: &str| claim(name, 80);
    match error {
        FillError::Missing(missing) => format!(
            "Variable \"{}\" has no default: give it in \"values\"",
            name(&missing)
        ),
        FillError::Unknown(unknown) => {
            format!("The snippet has no variable \"{}\"", name(&unknown))
        }
        FillError::Bad(bad, BadValue::Empty) => {
            format!("The value of \"{}\" must not be empty", name(&bad))
        }
        FillError::Bad(bad, BadValue::Control) => format!(
            "The value of \"{}\" has a line break or a control character",
            name(&bad)
        ),
    }
}

/// Words the agent said about itself, fit for one line.
fn claim(text: &str, max: usize) -> String {
    let shown = reveal(text.trim()).text.replace('\n', " ");
    shorten(shown.trim(), max)
}

/// The answers of the person's phone. It is the only way a production request
/// runs without the computer confirming who is there: the owner of Boxfish
/// decided that two taps on their own paired phone stand in for that. There is
/// one desk for one broker, and only the part that talks to the phone holds it.
pub struct PhoneDesk {
    broker: Broker,
}

impl PhoneDesk {
    /// Whether this request can only be rejected from the phone.
    pub fn computer_only(request: &Request) -> bool {
        request.action == Action::WriteFile || request.shown.hidden
    }

    /// The first tap on a production request. [`PhoneDesk::approve`] does not
    /// run one without it.
    pub fn first_tap(&self, id: RequestId) -> Result<(), DecisionError> {
        self.arm(id, true)
    }

    /// Back from the question of the second tap.
    pub fn step_back(&self, id: RequestId) -> Result<(), DecisionError> {
        self.arm(id, false)
    }

    fn arm(&self, id: RequestId, armed: bool) -> Result<(), DecisionError> {
        let mut state = self.broker.state();
        let pending = state.pending.get_mut(&id).ok_or(DecisionError::Gone)?;
        if armed && Self::computer_only(&pending.request) {
            return Err(DecisionError::ComputerOnly);
        }
        pending.armed = armed;
        Ok(())
    }

    /// Lets this one request run. There is no "always" here.
    pub fn approve(&self, id: RequestId) -> Result<(), DecisionError> {
        // A host edited a moment ago withdraws its requests first.
        self.broker.hosts_changed();
        let state = self.broker.state();
        let pending = state.pending.get(&id).ok_or(DecisionError::Gone)?;
        if Self::computer_only(&pending.request) {
            return Err(DecisionError::ComputerOnly);
        }
        if pending.request.production && !pending.armed {
            return Err(DecisionError::Unconfirmed);
        }
        self.broker.close_by_phone(state, id, Closing::Approved)
    }

    pub fn deny(&self, id: RequestId) -> Result<(), DecisionError> {
        let state = self.broker.state();
        self.broker.close_by_phone(state, id, Closing::Denied)
    }

    /// Until when the request would wait if the phone got it now.
    pub fn deadline(&self, id: RequestId) -> Option<SystemTime> {
        let state = self.broker.state();
        let pending = state.pending.get(&id)?;
        let limits = self.broker.limits();
        let name = pending.request.agent.claimed_name.as_str();
        let ttl = match WAITS_LONG.contains(&name) {
            true => limits.phone_ttl.max(limits.request_ttl),
            false => limits.request_ttl,
        };
        Some(pending.request.created + ttl)
    }

    /// The phone has the request: it now waits until [`PhoneDesk::deadline`].
    pub fn delivered(&self, id: RequestId) {
        let Some(until) = self.deadline(id) else {
            return;
        };
        let left = until.duration_since(SystemTime::now()).unwrap_or_default();
        if let Some(pending) = self.broker.state().pending.get_mut(&id) {
            pending.until = pending.until.max(Instant::now() + left);
        }
    }
}

/// A production host never lets agents act unasked. `Host` already says so;
/// this does not rely on it.
fn access_of(host: &Host) -> AgentAccess {
    match host.agent_access() {
        AgentAccess::Allow if host.environment == Environment::Production => AgentAccess::Ask,
        access => access,
    }
}

/// The host's server in the words of [`Session::target`].
fn wire_target(host: &Host) -> String {
    let mut wire = host.clone();
    wire.address = host.address.trim().to_string();
    wire.user = host.user.trim().to_string();
    wire.target()
}

/// The host's server and every host on the way to it: the same address may be
/// another server on another network.
fn way(host: &Host, hosts: &[Host]) -> Vec<String> {
    let through = ssh::route(host, hosts);
    let steps = through.iter().chain([host]);
    steps
        .map(|host| format!("{} {}", host.id, host.target()))
        .collect()
}

fn is_production(host: &Host) -> bool {
    host.environment == Environment::Production
}

/// By id, or by a name that only one visible host has. Hidden hosts take no
/// part, so they cannot be told from missing ones.
fn find_host<'a>(hosts: &'a [Host], wanted: &str) -> Option<&'a Host> {
    let mut visible = hosts
        .iter()
        .filter(|host| access_of(host) != AgentAccess::None);
    if let Some(host) = visible.clone().find(|host| host.id == wanted) {
        return Some(host);
    }
    let mut named = visible.by_ref().filter(|host| host.name == wanted);
    let host = named.next()?;
    named.next().is_none().then_some(host)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64)
}

fn shorten(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

impl Broker {
    /// Loads the saved rules and the tail of the journal from `config.dir`.
    pub fn new(workspace: Arc<dyn Workspace>, config: BrokerConfig) -> Self {
        let dir = config.dir.as_deref();
        let limits = &config.limits;
        let journal = Journal::open(dir, limits.journal_file_bytes, limits.journal_memory);
        let replies = Replies::new(dir);
        let state = State {
            stopped: false,
            person: false,
            phone_taken: false,
            by_phone: HashSet::new(),
            next_id: 0,
            agents: HashMap::new(),
            pending: BTreeMap::new(),
            questions: HashMap::new(),
            running: HashMap::new(),
            rules: journal::load_rules(dir),
            passes: BTreeMap::new(),
            listeners: Vec::new(),
            held: HashMap::new(),
            recent: HashMap::new(),
        };
        let inner = Arc::new(Inner {
            workspace,
            config,
            state: Mutex::new(state),
            journal,
            replies,
            connecting: Mutex::new(HashMap::new()),
        });
        runtime().spawn(housekeeping(Arc::downgrade(&inner)));
        let broker = Self { inner };
        broker.hosts_changed();
        // Decrypting takes a moment: the window does not wait for it.
        let loading = broker.clone();
        runtime().spawn_blocking(move || {
            let inner = &loading.inner;
            inner.replies.expire(now_ms());
            let records = inner.replies.load(&inner.journal.recent(RECORDS));
            if !records.is_empty() {
                loading.state().emit(Event::Records(Arc::new(records)));
            }
        });
        broker
    }

    /// Whether what agents get back is saved, encrypted, for a month. On at
    /// first. Records saved earlier stay either way.
    pub fn keep_replies(&self, on: bool) {
        self.inner.replies.switch(on);
    }

    /// What a line of the journal did, from memory or from disk. Reads files:
    /// not for the thread that draws.
    pub fn record(&self, entry: &JournalEntry) -> Option<Arc<Record>> {
        entry.record.clone().or_else(|| {
            self.inner
                .replies
                .load(std::slice::from_ref(entry))
                .remove(&entry.reply)
        })
    }

    /// Deletes the journal and everything saved with it.
    pub fn clear_journal(&self) -> std::io::Result<()> {
        self.inner.replies.clear()?;
        self.inner.journal.clear()?;
        self.state().emit(Event::JournalCleared);
        Ok(())
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap()
    }

    fn limits(&self) -> &Limits {
        &self.inner.config.limits
    }

    /// Everything that happens from now on.
    pub fn subscribe(&self) -> Events {
        let (tx, receiver) = mpsc::unbounded_channel();
        self.state().listeners.push(tx);
        Events { receiver }
    }

    /// Requests waiting for a decision, oldest first.
    pub fn pending(&self) -> Vec<Request> {
        let state = self.state();
        state
            .pending
            .values()
            .map(|pending| (*pending.request).clone())
            .collect()
    }

    /// Agents connected right now that have said who they are.
    pub fn agents(&self) -> Vec<AgentInfo> {
        let state = self.state();
        let mut agents: Vec<AgentInfo> = state
            .agents
            .values()
            .filter(|agent| agent.announced)
            .map(|agent| agent.info.clone())
            .collect();
        agents.sort_by_key(|agent| agent.id);
        agents
    }

    /// While on, [`Broker::approve`] refuses requests to production hosts:
    /// only [`Broker::approve_confirmed`] lets them run. Off at first. Every
    /// way to allow such a request ends here, whatever was pressed.
    pub fn require_person(&self, on: bool) {
        self.state().person = on;
    }

    /// The desk for the answers of a phone. `None` after the first call.
    pub fn phone_desk(&self) -> Option<PhoneDesk> {
        let taken = std::mem::replace(&mut self.state().phone_taken, true);
        (!taken).then(|| PhoneDesk {
            broker: self.clone(),
        })
    }

    fn close_by_phone(
        &self,
        mut state: MutexGuard<'_, State>,
        id: RequestId,
        how: Closing,
    ) -> Result<(), DecisionError> {
        let pending = state.pending.remove(&id).ok_or(DecisionError::Gone)?;
        state.by_phone.insert(id);
        state.emit(Event::RequestClosed { id, how });
        let _ = pending.decide.send(how);
        Ok(())
    }

    /// Lets this one request run.
    pub fn approve(&self, id: RequestId) -> Result<(), DecisionError> {
        self.decide(id, Closing::Approved, false)
    }

    /// The same, once the system has confirmed that the person who allows
    /// this very request is the owner of the computer.
    pub fn approve_confirmed(&self, id: RequestId) -> Result<(), DecisionError> {
        self.decide(id, Closing::Approved, true)
    }

    pub fn deny(&self, id: RequestId) -> Result<(), DecisionError> {
        self.decide(id, Closing::Denied, false)
    }

    fn decide(&self, id: RequestId, how: Closing, confirmed: bool) -> Result<(), DecisionError> {
        let mut state = self.state();
        let guarded = how == Closing::Approved && state.person && !confirmed;
        if guarded && state.pending.get(&id).is_some_and(|p| p.request.production) {
            return Err(DecisionError::Unconfirmed);
        }
        let pending = state.pending.remove(&id).ok_or(DecisionError::Gone)?;
        state.emit(Event::RequestClosed { id, how });
        let _ = pending.decide.send(how);
        Ok(())
    }

    /// Lets this connection of the agent do everything on this production host
    /// without questions for `term`, counted from now. The request runs at
    /// once, and so does everything else the agent has waiting for the host.
    pub fn approve_for(&self, id: RequestId, term: Duration) -> Result<(), DecisionError> {
        self.lend(id, term, false)
    }

    /// The same, once the system has confirmed that the person who gives the
    /// permission is the owner of the computer.
    pub fn approve_for_confirmed(
        &self,
        id: RequestId,
        term: Duration,
    ) -> Result<(), DecisionError> {
        self.lend(id, term, true)
    }

    fn lend(&self, id: RequestId, term: Duration, confirmed: bool) -> Result<(), DecisionError> {
        // A host edited a moment ago withdraws its requests first.
        self.hosts_changed();
        let hosts = self.inner.workspace.hosts();
        let mut state = self.state();
        let pending = state.pending.get(&id).ok_or(DecisionError::Gone)?;
        let request = pending.request.clone();
        let host = find_host(&hosts, &request.host_id).ok_or(DecisionError::HostChanged)?;
        if !request.production || !is_production(host) {
            return Err(DecisionError::NotProduction);
        }
        if host.target() != request.host_target {
            return Err(DecisionError::HostChanged);
        }
        if term < PASS_TERMS.0 || term > PASS_TERMS.1 {
            return Err(DecisionError::BadTerm);
        }
        if state.person && !confirmed {
            return Err(DecisionError::Unconfirmed);
        }
        let pass = PassId(state.next());
        let lease = Lease {
            agent: request.agent.clone(),
            host_id: host.id.clone(),
            host_name: host.name.clone(),
            host_target: host.target(),
            way: way(host, &hosts),
            term,
            spent: Duration::ZERO,
            seen: self.inner.config.clock.read(),
            taken: CancellationToken::new(),
        };
        let given = t!("Разрешено всё на {term}", term = term_text(term));
        self.note(&mut state, &lease, PASS_GIVEN, given, t!("выдано тобой"));
        state.passes.insert(pass, lease);
        state.emit(Event::PassesChanged);
        let covered: Vec<RequestId> = state
            .pending
            .values()
            .map(|pending| &pending.request)
            .filter(|other| {
                other.agent.id == request.agent.id
                    && other.host_id == request.host_id
                    && other.host_target == request.host_target
            })
            .map(|other| other.id)
            .collect();
        for id in covered {
            if let Some(pending) = state.pending.remove(&id) {
                let how = Closing::AllowedForTime(pass);
                state.emit(Event::RequestClosed { id, how });
                let _ = pending.decide.send(how);
            }
        }
        drop(state);
        runtime().spawn(run_out(Arc::downgrade(&self.inner), pass));
        Ok(())
    }

    /// Temporary permissions that hold right now, oldest first.
    pub fn passes(&self) -> Vec<Pass> {
        let mut state = self.state();
        let now = self.inner.config.clock.read();
        let passes = state.passes.iter_mut().filter_map(|(id, lease)| {
            let left = lease.left(now);
            (!left.is_zero()).then(|| Pass {
                id: *id,
                agent: lease.agent.clone(),
                host_id: lease.host_id.clone(),
                host_name: lease.host_name.clone(),
                host_target: lease.host_target.clone(),
                term: lease.term,
                left,
                until: now.1 + left,
            })
        });
        passes.collect()
    }

    /// Ends a temporary permission and cuts short what runs by it. What the
    /// person allowed one by one goes on. `false` when it is over already.
    pub fn take_back(&self, id: PassId) -> bool {
        let mut state = self.state();
        self.end_passes(&mut state, Ending::TakenBack, |at, _| at == id)
    }

    /// Writes down the permissions that have run out. No decision waits for
    /// this: each looks at the clocks itself.
    fn sweep(&self) {
        let mut state = self.state();
        let now = self.inner.config.clock.read();
        self.end_passes(&mut state, Ending::Expired, |_, lease| {
            lease.left(now).is_zero()
        });
    }

    fn end_passes(
        &self,
        state: &mut State,
        why: Ending,
        mut over: impl FnMut(PassId, &mut Lease) -> bool,
    ) -> bool {
        let ended: Vec<Lease> = state
            .passes
            .extract_if(.., |id, lease| over(*id, lease))
            .map(|(_, lease)| lease)
            .collect();
        for lease in &ended {
            if why == Ending::TakenBack {
                lease.taken.cancel();
            }
            let what = t!("Временное разрешение кончилось").to_string();
            self.note(state, lease, PASS_ENDED, what, why.text());
        }
        if !ended.is_empty() {
            state.emit(Event::PassesChanged);
        }
        !ended.is_empty()
    }

    /// A line of the journal about a temporary permission itself. Written while
    /// the state is held, so that it comes before what runs by it.
    fn note(&self, state: &mut State, lease: &Lease, action: &str, subject: String, detail: &str) {
        let entry = JournalEntry {
            time_ms: now_ms(),
            agent: lease.agent.claimed_name.clone(),
            agent_id: lease.agent.id.0,
            role: String::new(),
            project: String::new(),
            phone: false,
            pass: true,
            host_id: lease.host_id.clone(),
            host: lease.host_name.clone(),
            action: action.to_string(),
            subject,
            outcome: Outcome::Done,
            detail: detail.to_string(),
            reply: String::new(),
            record: None,
            unasked: None,
        };
        self.inner.journal.add(&entry);
        state.emit(Event::Journal(entry));
    }

    /// Approves the request and remembers the rule: this host, this action,
    /// this exact command or path. Refused on a production host, confirmed or
    /// not; the request then keeps waiting.
    pub fn allow_always(&self, id: RequestId) -> Result<Rule, DecisionError> {
        let hosts = self.inner.workspace.hosts();
        let mut state = self.state();
        let request = match state.pending.get(&id) {
            Some(pending) => pending.request.clone(),
            None => return Err(DecisionError::Gone),
        };
        let host = find_host(&hosts, &request.host_id).ok_or(DecisionError::HostChanged)?;
        if is_production(host) || request.production {
            return Err(DecisionError::Production);
        }
        if request.action == Action::WriteFile {
            return Err(DecisionError::WriteFile);
        }
        if !request.action.can_be_remembered() {
            return Err(DecisionError::EveryTime);
        }
        if host.target() != request.host_target {
            return Err(DecisionError::HostChanged);
        }
        let known = state.rules.iter().find(|rule| {
            rule.host_id == request.host_id
                && rule.action == request.action
                && rule.subject == request.rule_subject()
        });
        let rule = match known {
            Some(rule) => rule.clone(),
            None => {
                let rule = Rule {
                    id: format!("{:x}-{:x}", now_ms(), state.next()),
                    host_id: request.host_id.clone(),
                    action: request.action,
                    subject: request.rule_subject().to_string(),
                    created: now_ms() / 1000,
                };
                let mut rules = state.rules.clone();
                rules.push(rule.clone());
                journal::save_rules(self.inner.config.dir.as_deref(), &rules)
                    .map_err(|_| DecisionError::NotSaved)?;
                state.rules = rules;
                state.emit(Event::RulesChanged);
                rule
            }
        };
        if let Some(pending) = state.pending.remove(&id) {
            state.emit(Event::RequestClosed {
                id,
                how: Closing::AllowedAlways,
            });
            let _ = pending.decide.send(Closing::AllowedAlways);
        }
        Ok(rule)
    }

    /// The saved rules. Rules of production hosts are dropped first.
    pub fn rules(&self) -> Vec<Rule> {
        self.hosts_changed();
        self.state().rules.clone()
    }

    /// `false` when there is no such rule.
    pub fn revoke(&self, rule_id: &str) -> bool {
        self.drop_rules(|rule| rule.id == rule_id)
    }

    /// Revokes every rule of a host.
    pub fn revoke_host(&self, host_id: &str) -> bool {
        self.drop_rules(|rule| rule.host_id == host_id)
    }

    fn drop_rules(&self, mut gone: impl FnMut(&Rule) -> bool) -> bool {
        let mut state = self.state();
        let before = state.rules.len();
        state.rules.retain(|rule| !gone(rule));
        if state.rules.len() == before {
            return false;
        }
        // In memory the rules are gone whether or not the disk agrees.
        let _ = journal::save_rules(self.inner.config.dir.as_deref(), &state.rules);
        state.emit(Event::RulesChanged);
        true
    }

    /// Call after hosts were edited. Rules of hosts that became production
    /// are deleted for good, temporary permissions of hosts that are not what
    /// they were end, connections the broker opened to hosts now
    /// hidden from agents are closed, and requests that could not run any
    /// more stop waiting. The broker also does this by itself
    /// before every action.
    pub fn hosts_changed(&self) {
        let hosts = self.inner.workspace.hosts();
        self.drop_rules(|rule| {
            !rule.action.can_be_remembered()
                || hosts
                    .iter()
                    .any(|host| host.id == rule.host_id && is_production(host))
        });
        let closed: Vec<Session> = {
            let mut state = self.state();
            self.end_passes(&mut state, Ending::HostGone, |_, lease| {
                find_host(&hosts, &lease.host_id).is_none()
            });
            self.end_passes(&mut state, Ending::HostChanged, |_, lease| {
                find_host(&hosts, &lease.host_id).is_none_or(|host| !lease.is_for(host, &hosts))
            });
            let mut renamed = false;
            for lease in state.passes.values_mut() {
                if let Some(host) = find_host(&hosts, &lease.host_id) {
                    renamed |= lease.host_name != host.name;
                    lease.host_name = host.name.clone();
                }
            }
            if renamed {
                state.emit(Event::PassesChanged);
            }
            let stale: Vec<(RequestId, Closing)> = state
                .pending
                .values()
                .filter_map(|pending| {
                    let request = &pending.request;
                    let how = match find_host(&hosts, &request.host_id) {
                        None => Closing::HostGone,
                        Some(host)
                            if host.target() != request.host_target
                                || is_production(host) != request.production =>
                        {
                            Closing::HostChanged
                        }
                        Some(_) => return None,
                    };
                    Some((request.id, how))
                })
                .collect();
            for (id, how) in stale {
                if let Some(pending) = state.pending.remove(&id) {
                    state.emit(Event::RequestClosed { id, how });
                    let _ = pending.decide.send(how);
                }
            }
            let hidden: Vec<String> = state
                .held
                .keys()
                .filter(|id| find_host(&hosts, id).is_none())
                .cloned()
                .collect();
            hidden
                .iter()
                .filter_map(|id| state.held.remove(id))
                .map(|held| held.session)
                .collect()
        };
        drop(closed);
    }

    /// Denies everything waiting, cuts everything running, ends temporary
    /// permissions for good and blocks new calls until [`Broker::resume`].
    pub fn stop_all(&self) {
        let held: Vec<Held> = {
            let mut state = self.state();
            let was_stopped = std::mem::replace(&mut state.stopped, true);
            for (id, pending) in std::mem::take(&mut state.pending) {
                state.emit(Event::RequestClosed {
                    id,
                    how: Closing::Stopped,
                });
                let _ = pending.decide.send(Closing::Stopped);
            }
            self.end_passes(&mut state, Ending::Stopped, |_, _| true);
            for running in state.running.values() {
                running.cancel();
            }
            if !was_stopped {
                state.emit(Event::Stopped);
            }
            state.held.drain().map(|(_, held)| held).collect()
        };
        for held in held {
            held.session.disconnect();
        }
    }

    pub fn resume(&self) {
        let mut state = self.state();
        if std::mem::replace(&mut state.stopped, false) {
            state.emit(Event::Resumed);
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.state().stopped
    }

    /// Questions of connections in progress that still wait for an answer.
    /// `false` when the question is gone or the answer is of another kind.
    pub fn answer_connect(&self, id: QuestionId, answer: ConnectAnswer) -> bool {
        let mut state = self.state();
        let fits = state.questions.get(&id).is_some_and(|question| {
            matches!(
                (&question.ask, &answer),
                (ConnectAsk::HostKey(_), ConnectAnswer::TrustHostKey(_))
                    | (ConnectAsk::Secret(_), ConnectAnswer::Secret(_))
                    | (ConnectAsk::Prompt(_), ConnectAnswer::Prompt(_))
                    | (ConnectAsk::Store, ConnectAnswer::GiveUp)
            )
        });
        if !fits {
            return false;
        }
        if let Some(question) = state.questions.remove(&id) {
            state.emit(Event::ConnectQuestionClosed {
                id,
                answered: !matches!(answer, ConnectAnswer::GiveUp),
            });
            let _ = question.answer.send(answer);
        }
        true
    }

    /// The newest `limit` journal entries, newest last.
    pub fn journal(&self, limit: usize) -> Vec<JournalEntry> {
        self.inner.journal.recent(limit)
    }

    #[allow(clippy::too_many_arguments)]
    fn log(
        &self,
        agent: &AgentInfo,
        act: &Act,
        about: Option<About>,
        (phone, pass): (bool, bool),
        action: &str,
        entry: (Outcome, &str),
        record: Option<Record>,
        unasked: Option<Unasked>,
    ) {
        let time_ms = now_ms();
        let reply = record
            .as_ref()
            .map(|record| self.inner.replies.save(time_ms, record))
            .unwrap_or_default();
        let entry = JournalEntry {
            time_ms,
            reply,
            agent: agent.claimed_name.clone(),
            agent_id: agent.id.0,
            role: claim(&act.role, 60),
            project: claim(&act.project, 40),
            phone,
            pass,
            host_id: about
                .as_ref()
                .map(|about| about.host_id.to_string())
                .unwrap_or_default(),
            host: about
                .as_ref()
                .map(|about| about.host_name.to_string())
                .unwrap_or_default(),
            action: action.to_string(),
            subject: about.map_or(String::new(), |about| shorten(about.subject, 500)),
            outcome: entry.0,
            detail: entry.1.to_string(),
            record: record.map(Arc::new),
            unasked,
        };
        self.inner.journal.add(&entry);
        self.state().emit(Event::Journal(entry));
    }

    // ---- agents ----

    /// A new connection. `None` when too many agents are connected.
    pub(crate) fn agent_open(&self) -> Option<(AgentId, CancellationToken)> {
        let mut state = self.state();
        if state.agents.len() >= self.limits().max_agents {
            return None;
        }
        let id = AgentId(state.next());
        let gone = CancellationToken::new();
        let agent = Agent {
            info: AgentInfo {
                id,
                claimed_name: String::new(),
                claimed_version: String::new(),
            },
            announced: false,
            gone: gone.clone(),
        };
        state.agents.insert(id, agent);
        Some((id, gone))
    }

    /// Records what the agent says about itself.
    pub(crate) fn agent_says(&self, id: AgentId, name: &str, version: &str) {
        let mut state = self.state();
        let Some(agent) = state.agents.get_mut(&id) else {
            return;
        };
        agent.info.claimed_name = shorten(&reveal(name).text, 64);
        agent.info.claimed_version = shorten(&reveal(version).text, 32);
        if !std::mem::replace(&mut agent.announced, true) {
            let info = agent.info.clone();
            state.emit(Event::AgentConnected(info));
        }
    }

    /// The agent is gone: nothing of its can wait or run any more.
    pub(crate) fn agent_close(&self, id: AgentId) {
        let mut state = self.state();
        let Some(agent) = state.agents.remove(&id) else {
            return;
        };
        agent.gone.cancel();
        let waiting: Vec<RequestId> = state
            .pending
            .iter()
            .filter(|(_, pending)| pending.request.agent.id == id)
            .map(|(id, _)| *id)
            .collect();
        for id in waiting {
            if let Some(pending) = state.pending.remove(&id) {
                state.emit(Event::RequestClosed {
                    id,
                    how: Closing::AgentGone,
                });
                let _ = pending.decide.send(Closing::AgentGone);
            }
        }
        self.end_passes(&mut state, Ending::AgentGone, |_, lease| {
            lease.agent.id == id
        });
        if agent.announced {
            state.emit(Event::AgentDisconnected(agent.info));
        }
    }

    // ---- calls ----

    /// Runs one tool call. `cancel` fires when the agent withdraws it.
    pub(crate) async fn handle(
        &self,
        agent: AgentId,
        call: Call,
        cancel: CancellationToken,
    ) -> Result<Value, Refusal> {
        let found = {
            let state = self.state();
            state
                .agents
                .get(&agent)
                .map(|agent| (agent.info.clone(), agent.gone.clone()))
        };
        let (info, gone) = found.ok_or_else(Refusal::gone)?;
        match call {
            Call::ListHosts => self.list_hosts(),
            Call::ListSnippets { host } => self.list_snippets(&host),
            Call::Act(act) => self.act(&info, act, cancel, gone).await,
        }
    }

    fn list_hosts(&self) -> Result<Value, Refusal> {
        let hosts = self.inner.workspace.hosts();
        if self.is_stopped() {
            return Err(Refusal::stopped());
        }
        let hosts: Vec<Value> = hosts
            .iter()
            .filter(|host| access_of(host) != AgentAccess::None)
            .map(|host| {
                json!({
                    "id": host.id,
                    "name": host.name,
                    "group": host.group,
                    "target": host.target(),
                    "environment": host.environment,
                    "access": access_of(host),
                    "os": host.os.as_ref().map(|os| os.name.clone()),
                    "connected": self.live(host).is_some(),
                })
            })
            .collect();
        Ok(json!({
            "hosts": hosts,
            "note": "access \"ask\": an action may wait for the user's approval in Boxfish, which can take minutes. access \"allow\": actions run at once, except docker_action, which may wait for the user. On every listed host server_info and docker_list run at once.",
        }))
    }

    fn list_snippets(&self, wanted: &str) -> Result<Value, Refusal> {
        let hosts = self.inner.workspace.hosts();
        if self.is_stopped() {
            return Err(Refusal::stopped());
        }
        let host = find_host(&hosts, wanted).ok_or_else(|| Refusal::not_found(wanted))?;
        let snippets: Vec<Value> = self
            .inner
            .workspace
            .snippets(host)
            .iter()
            .map(|snippet| {
                let mut told = json!({
                    "id": snippet.id,
                    "name": snippet.name,
                    "command": snippet.command,
                });
                let asked: Vec<Value> = variables::variables(&snippet.command)
                    .into_iter()
                    .map(|v| json!({"name": v.name, "default": v.default}))
                    .collect();
                if !asked.is_empty() {
                    told["variables"] = asked.into();
                }
                told
            })
            .collect();
        Ok(json!({"host": host.name, "snippets": snippets}))
    }

    /// The gate: finds the host, checks the request and either lets it
    /// through or queues it for the person.
    fn admit(
        &self,
        info: &AgentInfo,
        act: &Act,
        found: Option<Found>,
    ) -> Result<(Arc<Request>, Entry), Refusal> {
        self.hosts_changed();
        self.sweep();
        let hosts = self.inner.workspace.hosts();
        let limits = self.limits();
        let mut state = self.state();
        if state.stopped {
            return Err(Refusal::stopped());
        }
        let host = find_host(&hosts, &act.host).ok_or_else(|| Refusal::not_found(&act.host))?;

        // The container was looked for on the server the host pointed at then.
        if found
            .as_ref()
            .is_some_and(|found| found.host_id != host.id || found.host_target != host.target())
        {
            return Err(Refusal::changed());
        }
        let container = found.map(|found| found.container);
        let id = || {
            let container = container.as_ref();
            container.map(|c| &c.id).ok_or_else(Refusal::changed)
        };

        let mut snippet = None;
        let mut content = None;
        let mut filter = None;
        let mut timeout = None;
        let (action, subject) = match &act.what {
            What::Command {
                command,
                timeout: asked,
            } => {
                let seconds = asked.map_or(limits.command_timeout, Duration::from_secs);
                timeout = Some(seconds.clamp(Duration::from_secs(1), limits.max_command_timeout));
                (Action::RunCommand, command.clone())
            }
            What::Snippet { wanted, values } => {
                let snippets = self.inner.workspace.snippets(host);
                let found = snippets
                    .iter()
                    .find(|snippet| snippet.id == *wanted)
                    .or_else(|| snippets.iter().find(|snippet| snippet.name == *wanted))
                    .ok_or_else(|| Refusal::invalid(format!("Snippet not found: {wanted}")))?;
                snippet = Some(found.name.clone());
                timeout = Some(limits.command_timeout);
                // Finished before the person or a rule sees it.
                let command = variables::fill(&found.command, values)
                    .map_err(|error| Refusal::invalid(unfilled(error)))?;
                (Action::RunCommand, command)
            }
            What::ListDir(path) => (Action::ListDir, path.clone()),
            What::ReadFile(path) => (Action::ReadFile, path.clone()),
            What::WriteFile {
                path,
                content: text,
            } => {
                if text.len() as u64 > limits.max_file {
                    return Err(Refusal::invalid(format!(
                        "Content is too large: {} bytes, the limit is {} bytes",
                        text.len(),
                        limits.max_file
                    )));
                }
                content = Some(text.clone());
                (Action::WriteFile, path.clone())
            }
            What::Terminal => (Action::ReadTerminal, String::new()),
            What::ServerInfo => (Action::ServerInfo, String::new()),
            What::DockerList => (Action::DockerList, String::new()),
            What::DockerLogs {
                tail,
                since,
                contains,
                ..
            } => {
                filter = contains.clone();
                let command = log_command(id()?, *tail, since.as_ref());
                (Action::DockerLogs, command)
            }
            What::DockerAction { action, .. } => {
                let command = action.command(id()?);
                let action = match action {
                    DockerAction::Start => Action::DockerStart,
                    DockerAction::Stop => Action::DockerStop,
                    DockerAction::Restart => Action::DockerRestart,
                };
                (action, command)
            }
        };
        if action.is_probe() {
            state.take(&host.id, action.as_str(), limits.probes_per_minute)?;
        } else if action != Action::ReadTerminal && subject.is_empty() {
            return Err(Refusal::invalid("The command or path is empty"));
        }
        if subject.len() > limits.max_subject {
            return Err(Refusal::invalid(format!(
                "The command or path is too long: the limit is {} bytes",
                limits.max_subject
            )));
        }

        let production = is_production(host);
        let created = SystemTime::now();
        let until = Instant::now() + limits.request_ttl;
        let request = Arc::new(Request {
            id: RequestId(state.next()),
            agent: info.clone(),
            host_id: host.id.clone(),
            host_name: host.name.clone(),
            host_target: host.target(),
            production,
            action,
            shown: reveal(&subject),
            subject,
            snippet,
            container,
            filter,
            content_shown: content.as_deref().map(reveal_content),
            content,
            reason: shorten(&reveal(&act.reason).text, 500),
            role: claim(&act.role, 60),
            project: claim(&act.project, 40),
            timeout,
            created,
            expires: created + limits.request_ttl,
            can_allow_always: !production && action.can_be_remembered(),
        });

        if let Some(leave) = state.standing(host, &request) {
            return Ok((request, Entry::Standing(leave)));
        }
        let now = self.inner.config.clock.read();
        if let Some(pass) = state.pass_of(info.id, host, &hosts, now) {
            return Ok((request, Entry::Pass(pass)));
        }
        let waiting = state
            .pending
            .values()
            .filter(|pending| pending.request.agent.id == info.id)
            .count();
        if waiting >= limits.max_pending_per_agent {
            return Err(Refusal::new(
                Outcome::Refused,
                format!(
                    "Too many requests are waiting for the user ({waiting}). Wait for an answer first."
                ),
                t!("слишком много ожидающих запросов"),
            ));
        }
        let (decide, decided) = oneshot::channel();
        state.pending.insert(
            request.id,
            Pending {
                request: request.clone(),
                decide,
                until,
                armed: false,
            },
        );
        state.emit(Event::Requested(Box::new((*request).clone())));
        Ok((request, Entry::Asked(decided)))
    }

    /// Returns when the request has waited long enough. The end may move
    /// while this sleeps.
    async fn wait_out(&self, id: RequestId) {
        loop {
            let until = self.state().pending.get(&id).map(|pending| pending.until);
            match until {
                Some(until) if until > Instant::now() => {
                    tokio::time::sleep_until(until.into()).await;
                }
                Some(_) => return,
                // Decided: the other branch of the caller has the answer.
                None => return std::future::pending().await,
            }
        }
    }

    /// Stops the wait unless the person has decided a moment earlier.
    fn withdraw(
        &self,
        id: RequestId,
        how: Closing,
        decided: &mut oneshot::Receiver<Closing>,
    ) -> Closing {
        let mut state = self.state();
        match state.pending.remove(&id) {
            Some(_) => {
                state.emit(Event::RequestClosed { id, how });
                how
            }
            None => decided.try_recv().unwrap_or(how),
        }
    }

    async fn act(
        &self,
        info: &AgentInfo,
        act: Act,
        cancel: CancellationToken,
        gone: CancellationToken,
    ) -> Result<Value, Refusal> {
        let found = match act.what.container() {
            Some(wanted) => Some(self.look_up(info, &act, wanted, &cancel, &gone).await?),
            None => None,
        };
        let (request, entry) = match self.admit(info, &act, found) {
            Ok(admitted) => admitted,
            Err(refusal) => {
                let detail = (refusal.outcome, refusal.detail.as_str());
                self.log(
                    info,
                    &act,
                    None,
                    (false, false),
                    act.tool,
                    detail,
                    None,
                    None,
                );
                return Err(refusal);
            }
        };
        // What a temporary permission let out of the card was asked about, and
        // the person saw it there.
        let leave = match entry {
            Entry::Standing(leave) => Some(leave),
            Entry::Pass(_) => Some(Leave::Pass),
            Entry::Asked(_) => None,
        };
        let asked = leave.is_none();
        let grant = self.decision(&request, &act, entry, &cancel, &gone).await;
        let pass = matches!(grant, Ok(Grant::Pass(_)));
        let result = match grant {
            Ok(grant) => self.run(&request, &act, grant, cancel, gone).await,
            Err(refusal) => Err(refusal),
        };
        let end = finish(&request, &result);
        let unasked = leave.map(|by| Unasked {
            action: request.action,
            by,
            done: end.is_good(request.action) || ran_to_its_end(&request, &result),
        });
        let phone = {
            let mut state = self.state();
            let phone = state.by_phone.remove(&request.id);
            if asked {
                state.emit(Event::Finished {
                    id: request.id,
                    end,
                });
            }
            phone
        };
        let (outcome, detail): (Outcome, String) = match &result {
            Ok(_) if phone => (Outcome::Done, t!("разрешено с телефона").into()),
            Ok(_) if pass => (Outcome::Done, t!("по временному разрешению").into()),
            Ok(_) if asked => (Outcome::Done, t!("разрешено тобой").into()),
            Ok(_) => (Outcome::Done, t!("без вопроса").into()),
            Err(refusal) if phone && refusal.outcome == Outcome::Denied => {
                (refusal.outcome, t!("отклонено с телефона").into())
            }
            Err(refusal) if phone => {
                let detail = t!("разрешено с телефона, {error}", error = refusal.detail);
                (refusal.outcome, detail)
            }
            Err(refusal) if pass => {
                let detail = t!("по временному разрешению, {error}", error = refusal.detail);
                (refusal.outcome, detail)
            }
            Err(refusal) => (refusal.outcome, refusal.detail.clone()),
        };
        let record = ops::record(&request, &result);
        let about = Some(About::request(&request));
        self.log(
            info,
            &act,
            about,
            (phone, pass),
            act.tool,
            (outcome, &detail),
            Some(record),
            unasked,
        );
        result
    }

    /// Finds the container the agent named, connecting when there is no
    /// connection. It runs `docker ps` and nothing else, before any card.
    async fn look_up(
        &self,
        info: &AgentInfo,
        act: &Act,
        wanted: &str,
        cancel: &CancellationToken,
        gone: &CancellationToken,
    ) -> Result<Found, Refusal> {
        self.hosts_changed();
        let hosts = self.inner.workspace.hosts();
        let place = {
            let mut state = self.state();
            match find_host(&hosts, &act.host) {
                _ if state.stopped => Err(Refusal::stopped()),
                None => Err(Refusal::not_found(&act.host)),
                Some(host) => state
                    .take(&host.id, "docker_lookup", self.limits().lookups_per_minute)
                    .map(|()| Place {
                        agent: info.clone(),
                        host_id: host.id.clone(),
                        host_name: host.name.clone(),
                        host_target: host.target(),
                        wanted: act.host.clone(),
                    }),
            }
        };
        let place = match place {
            Ok(place) => place,
            Err(refusal) => {
                let detail = (refusal.outcome, refusal.detail.as_str());
                self.log(
                    info,
                    act,
                    None,
                    (false, false),
                    act.tool,
                    detail,
                    None,
                    None,
                );
                return Err(refusal);
            }
        };
        let work = async {
            let session = self.session(&place).await?;
            let containers = session
                .containers()
                .await
                .map_err(|error| Refusal::ssh(&error))?
                .map_err(|error| docker::refusal(&error))?;
            docker::resolve(containers, wanted)
        };
        let result = self.unless_cut(cancel, gone, None, work).await;
        match result {
            Ok(container) => Ok(Found {
                host_id: place.host_id,
                host_target: place.host_target,
                container,
            }),
            Err(refusal) => {
                let subject = reveal(wanted).text;
                let record = Record {
                    subject: subject.clone(),
                    reason: shorten(&reveal(&act.reason).text, 500),
                    parts: vec![ops::refused(&refusal)],
                };
                let about = About {
                    host_id: &place.host_id,
                    host_name: &place.host_name,
                    subject: &subject,
                };
                let detail = (refusal.outcome, refusal.detail.as_str());
                self.log(
                    info,
                    act,
                    Some(about),
                    (false, false),
                    act.tool,
                    detail,
                    Some(record),
                    None,
                );
                Err(refusal)
            }
        }
    }

    /// Runs work on a server that "stop all", the agent leaving or withdrawing
    /// the call cuts short, and so does taking back the permission it runs by.
    async fn unless_cut<T>(
        &self,
        cancel: &CancellationToken,
        gone: &CancellationToken,
        taken: Option<CancellationToken>,
        work: impl Future<Output = Result<T, Refusal>>,
    ) -> Result<T, Refusal> {
        let stop = CancellationToken::new();
        let key = {
            let mut state = self.state();
            if state.stopped {
                return Err(Refusal::stopped());
            }
            let key = state.next();
            state.running.insert(key, stop.clone());
            key
        };
        let _running = RunGuard { broker: self, key };
        let taken = async {
            match taken {
                Some(taken) => taken.cancelled_owned().await,
                None => std::future::pending().await,
            }
        };
        // "Stop all" also closes the connection, which can end the work with
        // an empty result: the reason for stopping is looked at first.
        tokio::select! {
            biased;
            _ = stop.cancelled() => Err(Refusal::stopped()),
            _ = gone.cancelled() => Err(Refusal::gone()),
            _ = cancel.cancelled() => Err(Refusal::cancelled()),
            _ = taken => Err(Refusal::taken_back()),
            result = work => match stop.is_cancelled() {
                true => Err(Refusal::stopped()),
                false => result,
            },
        }
    }

    /// Waits for the person when the call has to.
    async fn decision(
        &self,
        request: &Request,
        act: &Act,
        entry: Entry,
        cancel: &CancellationToken,
        gone: &CancellationToken,
    ) -> Result<Grant, Refusal> {
        match entry {
            Entry::Standing(_) => Ok(Grant::Standing),
            Entry::Pass(pass) => Ok(Grant::Pass(pass)),
            Entry::Asked(mut decided) => {
                // If the call is dropped, the request must not stay on screen.
                let guard = WaitGuard {
                    broker: self,
                    id: request.id,
                };
                let how = tokio::select! {
                    biased;
                    how = &mut decided => how.unwrap_or(Closing::Stopped),
                    _ = gone.cancelled() => self.withdraw(request.id, Closing::AgentGone, &mut decided),
                    _ = cancel.cancelled() => self.withdraw(request.id, Closing::AgentCancelled, &mut decided),
                    _ = self.wait_out(request.id) => {
                        self.withdraw(request.id, Closing::Expired, &mut decided)
                    }
                };
                std::mem::forget(guard);
                match how {
                    Closing::Approved | Closing::AllowedAlways => Ok(Grant::Human),
                    Closing::AllowedForTime(pass) => Ok(Grant::Pass(pass)),
                    Closing::Denied => Err(Refusal::new(
                        Outcome::Denied,
                        "The user denied this request. Do not retry it unchanged.",
                        t!("отклонено пользователем"),
                    )),
                    Closing::Expired => Err(Refusal::new(
                        Outcome::Expired,
                        "The user did not answer in time, so the request was withdrawn.",
                        t!("истёк срок ожидания"),
                    )),
                    Closing::AgentCancelled => Err(Refusal::cancelled()),
                    Closing::AgentGone => Err(Refusal::gone()),
                    Closing::HostGone => Err(Refusal::not_found(&act.host)),
                    Closing::HostChanged => Err(Refusal::changed()),
                    Closing::Stopped => Err(Refusal::stopped()),
                }
            }
        }
    }

    async fn run(
        &self,
        request: &Arc<Request>,
        act: &Act,
        grant: Grant,
        cancel: CancellationToken,
        gone: CancellationToken,
    ) -> Result<Value, Refusal> {
        let taken = match grant {
            Grant::Pass(pass) => {
                let state = self.state();
                let lease = state.passes.get(&pass).ok_or_else(Refusal::pass_over)?;
                Some(lease.taken.clone())
            }
            Grant::Human | Grant::Standing => None,
        };
        let work = async {
            let session = match request.action {
                Action::ReadTerminal => None,
                _ => Some(self.session(&Place::of(request, act)).await?),
            };
            // Minutes may have passed since the gate: check again right now.
            let target = self.recheck(request, act, grant, session.as_ref())?;
            let workspace = &self.inner.workspace;
            // Only what nobody approved by itself is ended on the server.
            let by_pass = matches!(grant, Grant::Pass(_));
            ops::execute(workspace, self.limits(), request, session, &target, by_pass).await
        };
        self.unless_cut(&cancel, &gone, taken, work).await
    }

    /// The last check before execution: nothing may have changed since the
    /// request was shown or let through, and the connection must go to the
    /// server the request named. Returns that server as a connection calls it.
    fn recheck(
        &self,
        request: &Request,
        act: &Act,
        grant: Grant,
        session: Option<&Session>,
    ) -> Result<String, Refusal> {
        let hosts = self.inner.workspace.hosts();
        let mut state = self.state();
        if state.stopped {
            return Err(Refusal::stopped());
        }
        if !state.agents.contains_key(&request.agent.id) {
            return Err(Refusal::gone());
        }
        let host =
            find_host(&hosts, &request.host_id).ok_or_else(|| Refusal::not_found(&act.host))?;
        let production = is_production(host);
        if host.target() != request.host_target || production != request.production {
            return Err(Refusal::changed());
        }
        match grant {
            Grant::Human => {}
            Grant::Standing if state.standing(host, request).is_some() => {}
            Grant::Standing => return Err(Refusal::changed()),
            // The clocks are read again: the time may have run out since.
            Grant::Pass(pass) => {
                let now = self.inner.config.clock.read();
                if state.pass_of(request.agent.id, host, &hosts, now) != Some(pass) {
                    return Err(Refusal::pass_over());
                }
            }
        }
        if session.is_some_and(|session| !session.matches(host)) {
            return Err(Refusal::changed());
        }
        Ok(wire_target(host))
    }

    // ---- connections ----

    /// A connection that goes where the host points now. One made before the
    /// host was edited is of no use: it leads to the old server.
    fn live(&self, host: &Host) -> Option<Session> {
        let fits = |session: &Session| session.is_alive() && session.matches(host);
        let own = self.inner.workspace.session(host);
        if let Some(session) = own.filter(fits) {
            return Some(session);
        }
        let mut state = self.state();
        match state.held.get_mut(&host.id) {
            Some(held) if fits(&held.session) => {
                held.used = Instant::now();
                Some(held.session.clone())
            }
            Some(_) => {
                state.held.remove(&host.id);
                None
            }
            None => None,
        }
    }

    /// The host as it is now, if it is still the one the request showed.
    fn shown_host(&self, place: &Place) -> Result<Host, Refusal> {
        let hosts = self.inner.workspace.hosts();
        let host =
            find_host(&hosts, &place.host_id).ok_or_else(|| Refusal::not_found(&place.wanted))?;
        match host.target() == place.host_target {
            true => Ok(host.clone()),
            false => Err(Refusal::changed()),
        }
    }

    async fn session(&self, place: &Place) -> Result<Session, Refusal> {
        if let Some(session) = self.live(&self.shown_host(place)?) {
            return Ok(session);
        }
        // Two agents wanting one host must not open two connections.
        let lock = {
            let mut connecting = self.inner.connecting.lock().unwrap();
            connecting.entry(place.host_id.clone()).or_default().clone()
        };
        let since = Instant::now();
        let mut store_failed = lock.lock().await;
        // The one before asked the same store about the same host while this
        // one waited: it is not asked all over again.
        if let Some((_, error)) = store_failed.as_ref().filter(|(at, _)| *at >= since) {
            return Err(Refusal::ssh(error));
        }
        let host = &self.shown_host(place)?;
        if let Some(session) = self.live(host) {
            return Ok(session);
        }
        let mut options = self.inner.workspace.connect_options(host);
        options.shell = None;
        if let Some(saved) = &mut options.saved {
            // There may be nobody at the computer.
            saved.patience = Some(self.limits().store_wait);
        }
        let ssh::Connecting {
            mut events,
            control,
        } = ssh::connect(host, options);
        // Dropping `control` on any early return cancels the connection.
        let unanswered = || {
            Refusal::new(
                Outcome::Failed,
                "Connecting needs a decision from the user in Boxfish, and none was given.",
                t!("нет ответа на вопрос при подключении"),
            )
        };
        let mut store = None;
        loop {
            let event = tokio::select! {
                event = events.recv() => event,
                _ = given_up(&mut store) => return Err(Refusal::ssh(&SshError::Cancelled)),
            };
            match event {
                Some(ConnectEvent::StoreAsks(true)) => {
                    store = Some(self.put(place, ConnectAsk::Store));
                }
                Some(ConnectEvent::StoreAsks(false)) => {
                    if let Some((mut question, _)) = store.take() {
                        question.answered = true;
                    }
                }
                Some(ConnectEvent::HostKey(prompt)) => {
                    match self.ask(place, ConnectAsk::HostKey(prompt)).await {
                        Some(ConnectAnswer::TrustHostKey(trust)) => control.trust_host_key(trust),
                        _ => return Err(unanswered()),
                    }
                }
                Some(ConnectEvent::Secret(prompt)) => {
                    match self.ask(place, ConnectAsk::Secret(prompt)).await {
                        Some(ConnectAnswer::Secret(secret)) => control.send_secret(secret),
                        _ => return Err(unanswered()),
                    }
                }
                Some(ConnectEvent::Prompt(prompt)) => {
                    match self.ask(place, ConnectAsk::Prompt(prompt)).await {
                        Some(ConnectAnswer::Prompt(answers)) => control.answer_prompt(answers),
                        _ => return Err(unanswered()),
                    }
                }
                Some(ConnectEvent::Connected(connected)) => {
                    let session = connected.session;
                    let held = Held {
                        session: session.clone(),
                        used: Instant::now(),
                    };
                    self.state().held.insert(place.host_id.clone(), held);
                    self.inner.workspace.connected(&place.host_id, &session);
                    return Ok(session);
                }
                Some(ConnectEvent::Failed(error)) => {
                    let refusal = Refusal::ssh(&error);
                    if error.is_of_store() {
                        *store_failed = Some((Instant::now(), error));
                    }
                    return Err(refusal);
                }
                Some(_) => {}
                None => return Err(Refusal::ssh(&SshError::Cancelled)),
            }
        }
    }

    /// Puts a connection question to the person and waits for the answer. The
    /// agent never answers it.
    async fn ask(&self, place: &Place, ask: ConnectAsk) -> Option<ConnectAnswer> {
        let (_question, answered) = self.put(place, ask);
        tokio::time::timeout(self.limits().request_ttl, answered)
            .await
            .ok()?
            .ok()
    }

    /// The question is there as long as the first part is.
    fn put(
        &self,
        place: &Place,
        ask: ConnectAsk,
    ) -> (AskGuard<'_>, oneshot::Receiver<ConnectAnswer>) {
        let (answer, answered) = oneshot::channel();
        let id = {
            let mut state = self.state();
            let id = QuestionId(state.next());
            let question = Question {
                ask: ask.clone(),
                answer,
            };
            state.questions.insert(id, question);
            state.emit(Event::ConnectQuestion(Box::new(ConnectQuestion {
                id,
                agent: place.agent.clone(),
                host_id: place.host_id.clone(),
                host_name: place.host_name.clone(),
                host_target: place.host_target.clone(),
                ask,
            })));
            id
        };
        let guard = AskGuard {
            broker: self,
            id,
            answered: false,
        };
        (guard, answered)
    }
}

/// Returns when the person no longer wants to wait for the store.
async fn given_up(store: &mut Option<(AskGuard<'_>, oneshot::Receiver<ConnectAnswer>)>) {
    match store {
        Some((_, answer)) => drop(answer.await),
        None => std::future::pending().await,
    }
}

/// A container for one job ends by itself: started, it did all it had to.
fn ran_to_its_end(request: &Request, result: &Result<Value, Refusal>) -> bool {
    matches!(request.action, Action::DockerStart | Action::DockerRestart)
        && result.as_ref().is_ok_and(|value| {
            let now = &value["untrusted"];
            now["state"] == "exited" && now["exit_code"] == 0
        })
}

/// The end in a few words, without anything from the server.
fn finish(request: &Request, result: &Result<Value, Refusal>) -> Finish {
    match result {
        Err(refusal) => match (&refusal.end, refusal.outcome) {
            (Some(end), _) => end.clone(),
            (_, Outcome::Failed) => Finish::Failed,
            (_, Outcome::Stopped) => Finish::Stopped,
            (_, Outcome::Cancelled) => Finish::Cancelled,
            _ => Finish::Refused,
        },
        Ok(value) => match request.action {
            Action::RunCommand if value["signal"].is_string() => Finish::Signalled,
            Action::RunCommand => Finish::Exit(
                value["exit_code"]
                    .as_u64()
                    .and_then(|code| u32::try_from(code).ok()),
            ),
            action if action.changes_a_container() => {
                Finish::Container(value["untrusted"]["state"].as_str().map(String::from))
            }
            _ => Finish::Done,
        },
    }
}

struct WaitGuard<'a> {
    broker: &'a Broker,
    id: RequestId,
}

impl Drop for WaitGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.broker.state();
        if state.pending.remove(&self.id).is_some() {
            state.emit(Event::RequestClosed {
                id: self.id,
                how: Closing::AgentCancelled,
            });
        }
    }
}

struct RunGuard<'a> {
    broker: &'a Broker,
    key: u64,
}

impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        self.broker.state().running.remove(&self.key);
    }
}

struct AskGuard<'a> {
    broker: &'a Broker,
    id: QuestionId,
    answered: bool,
}

impl Drop for AskGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.broker.state();
        if state.questions.remove(&self.id).is_some() {
            state.emit(Event::ConnectQuestionClosed {
                id: self.id,
                answered: self.answered,
            });
        }
    }
}

/// Writes down the end of a temporary permission when its time is up. A short
/// sleep each time: the clock on the wall goes on while the computer sleeps,
/// and this timer may not.
async fn run_out(inner: Weak<Inner>, pass: PassId) {
    loop {
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let broker = Broker { inner };
        broker.sweep();
        let left = {
            let mut state = broker.state();
            let now = broker.inner.config.clock.read();
            state.passes.get_mut(&pass).map(|lease| lease.left(now))
        };
        drop(broker);
        let Some(left) = left else {
            return;
        };
        let nap = left.clamp(Duration::from_millis(1), Duration::from_secs(1));
        tokio::time::sleep(nap).await;
    }
}

/// Closes connections opened for agents once nobody has used them for a while.
async fn housekeeping(inner: Weak<Inner>) {
    let mut expired = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let Some(inner) = inner.upgrade() else {
            return;
        };
        if expired.elapsed() >= Duration::from_secs(60 * 60) {
            expired = Instant::now();
            inner.replies.expire(now_ms());
        }
        let idle = inner.config.limits.session_idle;
        let closed: Vec<Held> = {
            let mut state = inner.state.lock().unwrap();
            let busy = !state.running.is_empty();
            let stale: Vec<String> = state
                .held
                .iter()
                .filter(|(_, held)| {
                    !held.session.is_alive() || (!busy && held.used.elapsed() >= idle)
                })
                .map(|(id, _)| id.clone())
                .collect();
            stale
                .iter()
                .filter_map(|id| state.held.remove(id))
                .collect()
        };
        drop(closed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_only_a_person_can_resolve_say_so_and_leak_no_local_paths() {
        let local = r"C:\Users\someone\.ssh\known_hosts";
        let key = |host: &str| (host.to_string(), "ssh-ed25519".to_string());
        let (host, algorithm) = key("10.0.0.5");
        let errors = [
            SshError::WouldOverwriteInPlace("/etc/app.conf".into()),
            SshError::KnownHosts(format!("{local}: access denied")),
            SshError::HostCertificateUnsupported,
            SshError::HostKeyRevoked {
                host: host.clone(),
                algorithm: algorithm.clone(),
                fingerprint: "SHA256:abc".into(),
                known_hosts: local.into(),
                line: 3,
            },
            SshError::HostKeyChanged {
                host,
                algorithm,
                fingerprint: "SHA256:abc".into(),
                known_hosts: local.into(),
                line: 3,
            },
        ];
        for error in errors {
            let refusal = Refusal::ssh(&error);
            let message = &refusal.message;
            assert!(message.contains("nly the user"), "{message}");
            assert!(message.is_ascii(), "{message}");
            for hidden in [local, "someone", "SHA256", "access denied"] {
                assert!(!message.contains(hidden), "{message}");
            }
            // The person's journal keeps the full text.
            assert_eq!(refusal.detail, error.to_string());
            assert_eq!(refusal.outcome, Outcome::Failed);
        }
        // The remote path is the agent's own; it is named.
        let refusal = Refusal::ssh(&SshError::WouldOverwriteInPlace("/etc/app.conf".into()));
        assert!(refusal.message.contains("/etc/app.conf"));
        assert!(refusal.message.contains("did not write anything"));
    }
}
