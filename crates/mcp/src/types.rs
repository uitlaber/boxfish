//! What the window sees of agents and their requests.

use crate::reveal::Revealed;
use boxfish_core::model::{Host, Snippet};
use boxfish_core::ssh::{
    self, AuthPrompt, ConnectOptions, Container, HostKeyPrompt, SecretPrompt, SecretText, Session,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::mpsc;

/// One connection of an agent to the window. A reconnect gets a new id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AgentId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RequestId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct QuestionId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PassId(pub u64);

/// Who is asking. The name and version are what the agent said about itself
/// in `clientInfo`: any program of this user can say anything, so they are a
/// label for the person, never a verified identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInfo {
    pub id: AgentId,
    /// Self-reported, with invisible characters made visible. Empty when the
    /// agent has not said.
    pub claimed_name: String,
    /// Self-reported.
    pub claimed_version: String,
}

/// What an agent wants to do on a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    RunCommand,
    ListDir,
    ReadFile,
    WriteFile,
    ReadTerminal,
    ServerInfo,
    DockerList,
    DockerLogs,
    DockerStart,
    DockerStop,
    DockerRestart,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::RunCommand => "run_command",
            Action::ListDir => "list_dir",
            Action::ReadFile => "read_file",
            Action::WriteFile => "write_file",
            Action::ReadTerminal => "read_terminal",
            Action::ServerInfo => "server_info",
            Action::DockerList => "docker_list",
            Action::DockerLogs => "docker_logs",
            Action::DockerStart => "docker_start",
            Action::DockerStop => "docker_stop",
            Action::DockerRestart => "docker_restart",
        }
    }

    /// What the card and the message to a phone are headed with.
    pub fn ask_title(self) -> &'static str {
        match self {
            Action::RunCommand => t!("Агент просит выполнить команду"),
            Action::ListDir => t!("Агент просит показать папку"),
            Action::ReadFile => t!("Агент просит прочитать файл"),
            Action::WriteFile => t!("Агент просит записать файл"),
            Action::ReadTerminal => t!("Агент просит прочитать терминал"),
            Action::ServerInfo => t!("Агент просит сведения о сервере"),
            Action::DockerList => t!("Агент просит список контейнеров"),
            Action::DockerLogs => t!("Агент просит прочитать логи"),
            Action::DockerStart => t!("Агент просит запустить контейнер"),
            Action::DockerStop => t!("Агент просит остановить контейнер"),
            Action::DockerRestart => t!("Агент просит перезапустить контейнер"),
        }
    }

    /// For the approval card and the journal.
    pub fn title(self) -> &'static str {
        match self {
            Action::RunCommand => t!("Выполнить команду"),
            Action::ListDir => t!("Показать папку"),
            Action::ReadFile => t!("Прочитать файл"),
            Action::WriteFile => t!("Записать файл"),
            Action::ReadTerminal => t!("Прочитать терминал"),
            Action::ServerInfo => t!("Сведения о сервере"),
            Action::DockerList => t!("Список контейнеров"),
            Action::DockerLogs => t!("Логи контейнера"),
            Action::DockerStart => t!("Запустить контейнер"),
            Action::DockerStop => t!("Остановить контейнер"),
            Action::DockerRestart => t!("Перезапустить контейнер"),
        }
    }

    /// Fixed commands with nothing from the agent in them: they never wait for
    /// the person, on any host the agent sees.
    pub(crate) fn is_probe(self) -> bool {
        matches!(self, Action::ServerInfo | Action::DockerList)
    }

    /// Changes a container: a person allows each one, whatever the host says.
    pub fn changes_a_container(self) -> bool {
        matches!(
            self,
            Action::DockerStart | Action::DockerStop | Action::DockerRestart
        )
    }

    /// Only looks: nothing on the server changes by it. A command may do
    /// anything, so it is not one of these.
    pub fn only_reads(self) -> bool {
        matches!(
            self,
            Action::ListDir
                | Action::ReadFile
                | Action::ReadTerminal
                | Action::ServerInfo
                | Action::DockerList
                | Action::DockerLogs
        )
    }

    /// Whether an "always allow" rule may exist for it.
    pub fn can_be_remembered(self) -> bool {
        // A rule for a path would let any content into the file for ever.
        self != Action::WriteFile && !self.changes_a_container() && !self.is_probe()
    }
}

/// An action waiting for the person's decision. What is executed after
/// approval is exactly `subject` (and `content`), byte for byte.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub id: RequestId,
    pub agent: AgentInfo,
    pub host_id: String,
    pub host_name: String,
    /// `user@address` at the moment of the request. If the host is edited to
    /// point elsewhere before execution, the request is refused.
    pub host_target: String,
    pub production: bool,
    pub action: Action,
    /// The exact command or path. Empty for [`Action::ReadTerminal`].
    pub subject: String,
    /// `subject` for showing: invisible characters are spelled out.
    pub shown: Revealed,
    /// Name of the snippet when the command comes from `run_snippet`.
    pub snippet: Option<String>,
    /// The container of a Docker action, as it was when the request was made.
    pub container: Option<Container>,
    /// Only the lines of a log with these words are given to the agent.
    pub filter: Option<String>,
    /// New file contents for [`Action::WriteFile`].
    pub content: Option<String>,
    /// `content` for showing.
    pub content_shown: Option<Revealed>,
    /// The agent's explanation, with invisible characters spelled out.
    pub reason: String,
    /// What the agent calls its own job: a claim, shown and nothing more.
    /// Empty when it did not say.
    pub role: String,
    /// The folder the agent says it was started in, its last component only.
    /// A claim too.
    pub project: String,
    /// Time limit of the command.
    pub timeout: Option<Duration>,
    pub created: SystemTime,
    pub expires: SystemTime,
    /// `false` on a production host, for writing a file and for changing a
    /// container: there is no "always allow" there.
    pub can_allow_always: bool,
}

impl Request {
    /// What an "always allow" rule of this request says: the container's name
    /// for its log, whatever the id and the options; otherwise the exact
    /// command or path.
    pub fn rule_subject(&self) -> &str {
        match (&self.container, self.action) {
            (Some(container), Action::DockerLogs) => &container.name,
            _ => &self.subject,
        }
    }
}

/// The shortest and the longest a temporary permission may last.
pub const PASS_TERMS: (Duration, Duration) =
    (Duration::from_secs(60), Duration::from_secs(24 * 60 * 60));

/// `15 минут`, `1 час`, `1 час 30 минут`: for how long.
pub fn term_text(term: Duration) -> String {
    let minutes = term.as_secs() / 60;
    let whole = |hours| plural!(hours, "час", "часа", "часов");
    let rest = |minutes| plural!(minutes, "минуту", "минуты", "минут");
    match (minutes / 60, minutes % 60) {
        (0, minutes) => rest(minutes),
        (hours, 0) => whole(hours),
        (hours, minutes) => format!("{} {}", whole(hours), rest(minutes)),
    }
}

/// A temporary permission: this one connection of an agent does everything on
/// this one production host without questions. It lives in the memory of the
/// broker only, and this is a picture of it for the window: nothing here is
/// asked when the broker decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pass {
    pub id: PassId,
    pub agent: AgentInfo,
    pub host_id: String,
    pub host_name: String,
    /// As [`Request::host_target`].
    pub host_target: String,
    /// What the person gave.
    pub term: Duration,
    /// What is left of it now.
    pub left: Duration,
    /// When it ends, if the clock is not moved.
    pub until: SystemTime,
}

/// How a request stopped waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closing {
    Approved,
    AllowedAlways,
    /// The person gave the agent a temporary permission, and this request runs
    /// by it.
    AllowedForTime(PassId),
    Denied,
    /// Nobody answered in time.
    Expired,
    /// The agent withdrew the call.
    AgentCancelled,
    /// The agent disconnected.
    AgentGone,
    /// "Stop all" was pressed.
    Stopped,
    /// The host was removed or hidden from agents.
    HostGone,
    /// The host now points to another server or became production.
    HostChanged,
}

/// "Always allow": this host, this action, this exact command or path; for
/// reading a log, this name of a container.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub host_id: String,
    pub action: Action,
    /// Compared with the request byte for byte.
    pub subject: String,
    /// Unix seconds.
    pub created: u64,
}

/// Something only a person may decide while Boxfish connects for an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectAsk {
    /// A server key that is not in `known_hosts`.
    HostKey(HostKeyPrompt),
    /// A password or a key passphrase that is not saved.
    Secret(SecretPrompt),
    /// Questions from the server, such as a 2FA code.
    Prompt(AuthPrompt),
    /// The system asks the person whether Boxfish may have a saved secret.
    /// They answer the system; here the wait can only be given up.
    Store,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectQuestion {
    pub id: QuestionId,
    pub agent: AgentInfo,
    pub host_id: String,
    pub host_name: String,
    /// `user@address` of the host, as [`Request::host_target`].
    pub host_target: String,
    pub ask: ConnectAsk,
}

/// The person's answer; it must match the kind of the question.
#[derive(Debug, Clone)]
pub enum ConnectAnswer {
    TrustHostKey(bool),
    /// `None` cancels the connection.
    Secret(Option<SecretText>),
    /// `None` cancels the connection.
    Prompt(Option<Vec<String>>),
    /// Cancels the connection that waits for [`ConnectAsk::Store`].
    GiveUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Done,
    /// The server or the connection failed.
    Failed,
    Denied,
    Expired,
    /// Withdrawn by the agent, or the agent disconnected.
    Cancelled,
    /// Cut short or blocked by "stop all".
    Stopped,
    /// Not allowed: unknown host, a limit, changed permissions.
    Refused,
}

/// The newest lines of the journal that keep their [`Record`].
pub const RECORDS: usize = 500;

/// Whether what agents got back can be saved on this system: only where it can
/// be encrypted for the user.
pub const REPLIES_SAVED: bool = boxfish_core::seal::ENCRYPTS;

/// What one action did, in full, for the person. Output and files may hold
/// secrets: on disk it is always encrypted, see [`Broker::keep_replies`].
///
/// [`Broker::keep_replies`]: crate::Broker::keep_replies
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Record {
    /// The whole command or path, invisible characters spelled out.
    pub subject: String,
    /// The agent's explanation.
    pub reason: String,
    /// Titled texts, in Russian: the output, the file, the refusal.
    pub parts: Vec<(String, String)>,
}

/// Why nobody was asked about an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leave {
    /// A fixed command that looks at the server: it never asks.
    Probe,
    /// The host allows agents everything.
    Host,
    /// An "always allow" rule.
    Rule,
    /// A temporary permission.
    Pass,
}

/// An action that ran without a question to the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unasked {
    pub action: Action,
    pub by: Leave,
    /// It ended well: a command without the exit code zero did not.
    pub done: bool,
}

/// [`JournalEntry::action`] of the lines that are not a call of an agent: a
/// person gave a temporary permission, and it ended.
pub const PASS_GIVEN: &str = "pass_given";
pub const PASS_ENDED: &str = "pass_ended";

/// One line of the journal. The line itself never holds command output or file
/// contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    /// Unix milliseconds.
    pub time_ms: u64,
    /// Self-reported name of the agent.
    pub agent: String,
    pub agent_id: u64,
    /// As [`Request::role`] and [`Request::project`]: the agent's own words.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    /// The answer to this request came from the person's phone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub phone: bool,
    /// It ran by a temporary permission, or is about one: then `action` is
    /// [`PASS_GIVEN`] or [`PASS_ENDED`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pass: bool,
    #[serde(default)]
    pub host_id: String,
    #[serde(default)]
    pub host: String,
    /// Tool name, for example `run_command`.
    pub action: String,
    /// The command or path, invisible characters spelled out, shortened.
    #[serde(default)]
    pub subject: String,
    pub outcome: Outcome,
    /// For the person, in Russian.
    #[serde(default)]
    pub detail: String,
    /// The key of the saved record; empty when it was not saved.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reply: String,
    /// Only the newest lines have it at hand; [`Broker::record`] looks up
    /// the rest.
    ///
    /// [`Broker::record`]: crate::Broker::record
    #[serde(skip)]
    pub record: Option<Arc<Record>>,
    /// Set when nobody was asked. For whoever tells the person about it as it
    /// happens: lines read from disk do not have it.
    #[serde(skip)]
    pub unasked: Option<Unasked>,
}

#[derive(Debug, Clone)]
pub enum Event {
    AgentConnected(AgentInfo),
    AgentDisconnected(AgentInfo),
    /// A new request waits for a decision.
    Requested(Box<Request>),
    /// The request no longer waits and can never be approved.
    RequestClosed {
        id: RequestId,
        how: Closing,
    },
    /// What became of a request a person allowed.
    Finished {
        id: RequestId,
        end: Finish,
    },
    ConnectQuestion(Box<ConnectQuestion>),
    ConnectQuestionClosed {
        id: QuestionId,
        /// `false`: no longer needed, or the time is up.
        answered: bool,
    },
    Journal(JournalEntry),
    /// Saved records of earlier runs, by [`JournalEntry::reply`].
    Records(Arc<HashMap<String, Arc<Record>>>),
    JournalCleared,
    RulesChanged,
    /// A temporary permission was given or ended, see [`Broker::passes`].
    ///
    /// [`Broker::passes`]: crate::Broker::passes
    PassesChanged,
    Stopped,
    Resumed,
}

/// The end of an allowed request in a few words. It never carries output,
/// file contents or the text of an error, so it may leave the computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finish {
    Done,
    /// A command ran; `None` when the server gave no code.
    Exit(Option<u32>),
    Signalled,
    /// An action on a container, and its state afterwards in Docker's word.
    Container(Option<String>),
    Failed,
    /// Not run: something changed, or a limit.
    Refused,
    /// Not run: the store of saved secrets asked the person in vain.
    StoreSilent,
    /// Not run: the store did not give the saved secret.
    StoreRefused,
    Stopped,
    /// Cut short with the temporary permission it ran by.
    TakenBack,
    Cancelled,
}

impl Finish {
    /// Whether `action` did what it was for, as far as the server told. A
    /// command without an exit code was cut off, or nobody knows how it ended.
    pub fn is_good(&self, action: Action) -> bool {
        match self {
            Finish::Done | Finish::Exit(Some(0)) | Finish::Container(None) => true,
            Finish::Container(Some(state)) => {
                (state == "running") == (action != Action::DockerStop)
            }
            _ => false,
        }
    }
}

/// Receiver of broker events. Works on any executor.
pub struct Events {
    pub(crate) receiver: mpsc::UnboundedReceiver<Event>,
}

impl Events {
    /// `None` when the broker is gone.
    pub async fn recv(&mut self) -> Option<Event> {
        self.receiver.recv().await
    }

    /// `None` when nothing is waiting right now.
    pub fn try_recv(&mut self) -> Option<Event> {
        self.receiver.try_recv().ok()
    }

    /// Blocks the calling thread. Must not be called from a tokio runtime.
    pub fn recv_blocking(&mut self) -> Option<Event> {
        self.receiver.blocking_recv()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionError {
    /// The request was withdrawn, expired or is already decided.
    Gone,
    /// "Always allow" does not exist on a production host. The request keeps
    /// waiting for a plain approval.
    Production,
    /// The host was removed, hidden or edited since the request was shown.
    HostChanged,
    /// Writing a file is approved one at a time: a rule would let any
    /// content into that path for ever. The request keeps waiting.
    WriteFile,
    /// Starting and stopping containers is approved one at a time. The
    /// request keeps waiting.
    EveryTime,
    /// The rule could not be saved, so nothing was allowed.
    NotSaved,
    /// Writing a file, or a command with hidden characters: allowed only at
    /// the computer. The request keeps waiting.
    ComputerOnly,
    /// A click is not enough on a production host, see
    /// [`Broker::require_person`](crate::Broker::require_person). The request
    /// keeps waiting.
    Unconfirmed,
    /// A temporary permission exists only for production hosts. The request
    /// keeps waiting.
    NotProduction,
    /// Not within [`PASS_TERMS`]. The request keeps waiting.
    BadTerm,
}

impl std::fmt::Display for DecisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            DecisionError::Gone => t!("Запрос уже снят"),
            DecisionError::Production => t!("На боевом хосте нельзя разрешать навсегда"),
            DecisionError::HostChanged => t!("Хост изменился с момента запроса"),
            DecisionError::WriteFile => t!("Запись файла нельзя разрешить навсегда"),
            DecisionError::EveryTime => {
                t!("Управление контейнерами нельзя разрешить навсегда")
            }
            DecisionError::NotSaved => t!("Не удалось сохранить правило"),
            DecisionError::Unconfirmed => t!("Сначала нужно подтвердить, что это ты"),
            DecisionError::NotProduction => {
                t!("Временное разрешение бывает только для боевого хоста")
            }
            DecisionError::BadTerm => t!("Срок может быть от 1 минуты до 24 часов"),
            DecisionError::ComputerOnly => t!("Разрешить можно только на компьютере"),
        })
    }
}

impl std::error::Error for DecisionError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSnapshot {
    /// `user@address` of the server the terminal is connected to, as
    /// [`Session::target`] gives it. If the host was edited since, the text
    /// belongs to another server and is not given out.
    pub target: String,
    /// The visible screen and scrollback as plain text.
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct Limits {
    /// How long a request waits for the person.
    pub request_ttl: Duration,
    /// The longer wait of a request that reached the person's phone, for an
    /// agent known to wait that long.
    pub phone_ttl: Duration,
    /// Requests of one agent that may wait at the same time.
    pub max_pending_per_agent: usize,
    pub max_agents: usize,
    /// How long connecting for an agent waits while the system asks the person
    /// about a saved password. Servers usually hang up after two minutes.
    pub store_wait: Duration,
    /// stdout and stderr of a command together, bytes.
    pub max_output: usize,
    /// A file read or written, bytes.
    pub max_file: u64,
    pub max_dir_entries: usize,
    /// Terminal text returned, bytes.
    pub max_terminal: usize,
    /// A command or path, bytes.
    pub max_subject: usize,
    pub command_timeout: Duration,
    /// The longest time limit an agent may ask for.
    pub max_command_timeout: Duration,
    /// A connection opened for agents closes after this long without use.
    pub session_idle: Duration,
    /// Times a minute `server_info` or `docker_list` may run on one host, each
    /// of them: they need nobody's permission.
    pub probes_per_minute: usize,
    /// Times a minute the containers of one host are looked up for
    /// `docker_logs` and `docker_action`, before the person is asked.
    pub lookups_per_minute: usize,
    /// The longest wait for a container to settle after an action, and the
    /// pause between two looks.
    pub settle_for: Duration,
    pub settle_step: Duration,
    pub journal_file_bytes: u64,
    /// Lines kept in memory: about what the file and its older copy hold.
    pub journal_memory: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            request_ttl: Duration::from_secs(5 * 60),
            phone_ttl: Duration::from_secs(15 * 60),
            max_pending_per_agent: 4,
            max_agents: 16,
            store_wait: Duration::from_secs(90),
            max_output: 256 * 1024,
            max_file: 1024 * 1024,
            max_dir_entries: 2000,
            max_terminal: 64 * 1024,
            max_subject: 16 * 1024,
            command_timeout: Duration::from_secs(60),
            max_command_timeout: Duration::from_secs(10 * 60),
            session_idle: Duration::from_secs(10 * 60),
            probes_per_minute: 6,
            lookups_per_minute: 20,
            settle_for: Duration::from_secs(15),
            settle_step: Duration::from_secs(1),
            journal_file_bytes: 1024 * 1024,
            journal_memory: 5000,
        }
    }
}

/// The two clocks a temporary permission is measured by: one that nobody can
/// move, but that may stand while the computer sleeps, and the one on the
/// wall. Tests put their own.
#[derive(Clone)]
pub struct Clock(Arc<dyn Fn() -> (Instant, SystemTime) + Send + Sync>);

impl Clock {
    pub fn new(read: impl Fn() -> (Instant, SystemTime) + Send + Sync + 'static) -> Self {
        Self(Arc::new(read))
    }

    pub(crate) fn read(&self) -> (Instant, SystemTime) {
        (self.0)()
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::new(|| (Instant::now(), SystemTime::now()))
    }
}

impl std::fmt::Debug for Clock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Clock")
    }
}

#[derive(Debug, Clone, Default)]
pub struct BrokerConfig {
    /// Folder for `agent-rules.json` and `agent-journal.jsonl`. `None` keeps
    /// both in memory only.
    pub dir: Option<PathBuf>,
    pub limits: Limits,
    pub clock: Clock,
}

/// The window's side: data and connections. Called from the broker's own
/// threads, so answer from a snapshot that is safe to read there.
pub trait Workspace: Send + Sync + 'static {
    /// All hosts, with their snippets. Hosts whose
    /// [`Host::agent_access`] is `None` are never shown to agents.
    fn hosts(&self) -> Vec<Host>;

    /// Snippets offered on a host: its own by default; add shared ones here.
    fn snippets(&self, host: &Host) -> Vec<Snippet> {
        host.snippets.clone()
    }

    /// A live connection the window already has. It is used only while
    /// [`Session::matches`] the host as it is now.
    fn session(&self, host: &Host) -> Option<Session> {
        ssh::active_for(host)
    }

    /// How to connect when there is no live connection, and the store of saved
    /// secrets. This must not wait for the store itself. Anything missing is asked from the person by a
    /// [`Event::ConnectQuestion`], never from the agent.
    fn connect_options(&self, host: &Host) -> ConnectOptions {
        let _ = host;
        ConnectOptions::default()
    }

    /// The broker opened a connection for an agent. The broker keeps it
    /// until it is idle; the window may keep a clone.
    fn connected(&self, host_id: &str, session: &Session) {
        let _ = (host_id, session);
    }

    /// Text of the terminal open for this host, if there is one.
    fn terminal(&self, host_id: &str) -> Option<TerminalSnapshot>;
}
