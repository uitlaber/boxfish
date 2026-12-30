//! The window's side of the agents: the broker, the channel it listens on
//! and a mirror of its state for the screens.

use boxfish_core::{
    kept::KeptKeys,
    model::{AgentAccess, Host},
    secrets::{self, Store},
    ssh::{self, ConnectOptions, Jump, Saved},
};
use boxfish_mcp::{
    Action, AgentInfo, Broker, BrokerConfig, Clock, ConnectAnswer, ConnectAsk, ConnectQuestion,
    DecisionError, Endpoint, Event, JournalEntry, Limits, Pass, PassId, QuestionId, RECORDS,
    Request, RequestId, Rule, Server, SetupLines, TerminalSnapshot, Workspace, setup_lines,
};
use boxfish_telegram::{Status, Telegram};
use gpui_kit::{App, Context, EventEmitter, SharedString, Task};
use std::{
    collections::VecDeque,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;

/// Journal lines kept for the page.
const JOURNAL: usize = 5000;
/// Agents that have left and are still shown.
const GONE: usize = 5;
/// How long an agent's call waits for the window to hand over a terminal.
const SCREEN_WAIT: Duration = Duration::from_secs(3);

pub struct AgentsConfig {
    /// Folder of `agent-rules.json` and the journal. `None` keeps both in
    /// memory only.
    pub dir: Option<PathBuf>,
    /// Where agents connect. `None` does not listen at all.
    pub listen: Option<Endpoint>,
    /// The Boxfish program, for the lines of "Подключить агента".
    pub exe: PathBuf,
    /// `None` means `~/.ssh/known_hosts`.
    pub known_hosts: Option<PathBuf>,
    /// `None` means `~/.ssh`.
    pub ssh_dir: Option<PathBuf>,
    pub use_agent: bool,
    /// Where saved passwords are. `None` uses none.
    pub secrets: Option<Arc<dyn Store>>,
    pub limits: Limits,
    /// What temporary permissions are measured by.
    pub clock: Clock,
    /// Answering from a phone. `None` leaves it out altogether.
    pub telegram: Option<boxfish_telegram::Config>,
}

impl AgentsConfig {
    /// For the real window: the user's own channel and saved passwords.
    pub fn for_user(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            listen: Endpoint::for_current_user().ok(),
            exe: std::env::current_exe().unwrap_or_else(|_| "boxfish".into()),
            known_hosts: None,
            ssh_dir: None,
            use_agent: true,
            secrets: Some(Arc::new(secrets::System)),
            limits: Limits::default(),
            clock: Clock::default(),
            telegram: Some(telegram()),
        }
    }
}

/// The real bot server. A script taking screenshots may put a stand-in on this
/// computer in its place, in a build made for scripts only.
fn telegram() -> boxfish_telegram::Config {
    let config = boxfish_telegram::Config::system();
    #[cfg(feature = "driver")]
    if let Some(port) = std::env::var("BOXFISH_TELEGRAM_PORT")
        .ok()
        .and_then(|port| port.parse().ok())
    {
        return config.local(port);
    }
    config
}

struct ScreenAsk {
    host_id: String,
    reply: std::sync::mpsc::Sender<Option<TerminalSnapshot>>,
}

/// What the broker's threads may read.
struct Shared {
    hosts: Mutex<Vec<Host>>,
    known_hosts: Option<PathBuf>,
    ssh_dir: Option<PathBuf>,
    use_agent: bool,
    secrets: Option<Arc<dyn Store>>,
    keys: Option<KeptKeys>,
    screens: mpsc::UnboundedSender<ScreenAsk>,
}

impl Workspace for Shared {
    fn hosts(&self) -> Vec<Host> {
        self.hosts.lock().unwrap().clone()
    }

    fn connect_options(&self, host: &Host) -> ConnectOptions {
        let jump = |host| Jump {
            host,
            password: None,
            passphrase: None,
        };
        let via = ssh::route(host, &self.hosts.lock().unwrap());
        ConnectOptions {
            known_hosts: self.known_hosts.clone(),
            ssh_dir: self.ssh_dir.clone(),
            use_agent: self.use_agent,
            keys: self.keys.clone(),
            detect_os: false,
            saved: self.secrets.clone().map(|store| Saved {
                store,
                skip: None,
                patience: None,
            }),
            via: via.into_iter().map(jump).collect(),
            ..ConnectOptions::default()
        }
    }

    /// The terminal lives on the window's thread: ask it and wait a little.
    fn terminal(&self, host_id: &str) -> Option<TerminalSnapshot> {
        let (reply, answer) = std::sync::mpsc::channel();
        let ask = ScreenAsk {
            host_id: host_id.to_string(),
            reply,
        };
        self.screens.send(ask).ok()?;
        tokio::task::block_in_place(|| answer.recv_timeout(SCREEN_WAIT))
            .ok()
            .flatten()
    }
}

/// Something that waits for the person, oldest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Waiting {
    Request(Box<Request>),
    Question(Box<ConnectQuestion>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentsEvent {
    /// A new request or question waits for the person.
    Asked,
    /// An agent did something, or tried to, without a question. Reading is not
    /// told about.
    Acted(Box<JournalEntry>),
    /// The person wants to see this host's settings.
    OpenHost(String),
}

/// What the person is about to allow an agent on a production host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Allow {
    /// This one request.
    Once(Action),
    /// Everything, for this long.
    ForTime(Duration),
}

/// Asks the system whether the person at the computer is its owner. Gets what
/// is allowed and the name of the host, never the agent's own words. An
/// error is told to the person; dropping the task calls the question off.
type Confirm = Rc<dyn Fn(Allow, &str, &mut App) -> Task<Result<(), SharedString>>>;

/// Whether a host still is what a question named: the same server, reached
/// the same way and marked the same.
pub fn same_host(old: &Host, now: &Host) -> bool {
    let key = |host: &Host| {
        let Host { id, name, via, .. } = host.clone();
        (id, name, via, host.target(), host.environment)
    };
    key(old) == key(now)
}

type Screen = Box<dyn Fn(&str, &App) -> Option<TerminalSnapshot>>;

pub struct Agents {
    broker: Broker,
    shared: Arc<Shared>,
    exe: PathBuf,
    problem: Option<SharedString>,
    waiting: Vec<Waiting>,
    agents: Vec<AgentInfo>,
    gone: Vec<(AgentInfo, u64)>,
    journal: VecDeque<JournalEntry>,
    rules: Vec<Rule>,
    stopped: bool,
    telegram: Option<Telegram>,
    telegram_status: Status,
    screen: Option<Screen>,
    confirm: Option<Confirm>,
    /// The request the system asks the person about now.
    confirming: Option<(RequestId, Task<()>)>,
    /// Why the last request was not confirmed. It still waits.
    unconfirmed: Option<(RequestId, SharedString)>,
    _server: Option<Server>,
    _tasks: Vec<Task<()>>,
}

impl EventEmitter<AgentsEvent> for Agents {}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

impl Agents {
    pub fn new(config: AgentsConfig, hosts: Vec<Host>, cx: &mut Context<Self>) -> Self {
        let (screens, mut screen_asks) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            hosts: Mutex::new(hosts),
            known_hosts: config.known_hosts,
            ssh_dir: config.ssh_dir,
            use_agent: config.use_agent,
            secrets: config.secrets,
            keys: config.dir.as_deref().map(KeptKeys::new),
            screens,
        });
        let broker = Broker::new(
            shared.clone(),
            BrokerConfig {
                dir: config.dir,
                limits: config.limits,
                clock: config.clock,
            },
        );
        // Subscribed before the snapshot, so nothing falls between the two.
        let mut events = broker.subscribe();
        let waiting = broker
            .pending()
            .into_iter()
            .map(|request| Waiting::Request(Box::new(request)))
            .collect();

        let mut problem = None;
        let server =
            config.listen.and_then(|endpoint| {
                broker
                    .serve(&endpoint)
                    .inspect_err(|error| {
                        eprintln!("agents channel: {error}");
                        problem = Some(
                        t!("Агенты не могут подключиться к этому окну. Скорее всего, уже открыто \
                         другое окно Boxfish: они подключаются к нему.")
                            .into(),
                    );
                    })
                    .ok()
            });

        let pump = cx.spawn(async move |this, cx| {
            while let Some(event) = events.recv().await {
                if this
                    .update(cx, |this, cx| this.on_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        let screens = cx.spawn(async move |this, cx| {
            while let Some(ask) = screen_asks.recv().await {
                let Ok(snapshot) = this.update(cx, |this, cx| {
                    this.screen
                        .as_ref()
                        .and_then(|screen| screen(&ask.host_id, cx))
                }) else {
                    break;
                };
                let _ = ask.reply.send(snapshot);
            }
        });

        let telegram = config
            .telegram
            .and_then(|config| Telegram::start(&broker, config));
        let telegram_status = telegram.as_ref().map_or_else(Status::default, |telegram| {
            telegram.status().borrow().clone()
        });
        let mut tasks = vec![pump, screens];
        if let Some(mut status) = telegram.as_ref().map(Telegram::status) {
            tasks.push(cx.spawn(async move |this, cx| {
                while status.changed().await.is_ok() {
                    let now = status.borrow_and_update().clone();
                    let kept = this.update(cx, |this, cx| {
                        this.telegram_status = now;
                        cx.notify();
                    });
                    if kept.is_err() {
                        break;
                    }
                }
            }));
        }

        let mut journal: VecDeque<JournalEntry> = broker.journal(JOURNAL).into();
        journal.make_contiguous().reverse();
        Self {
            agents: broker.agents(),
            rules: broker.rules(),
            stopped: broker.is_stopped(),
            journal,
            waiting,
            gone: Vec::new(),
            problem,
            exe: config.exe,
            screen: None,
            confirm: None,
            confirming: None,
            unconfirmed: None,
            telegram,
            telegram_status,
            broker,
            shared,
            _server: server,
            _tasks: tasks,
        }
    }

    fn on_event(&mut self, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::AgentConnected(_) => self.agents = self.broker.agents(),
            Event::AgentDisconnected(info) => {
                self.agents = self.broker.agents();
                if !info.claimed_name.is_empty() {
                    self.gone
                        .retain(|(gone, _)| gone.claimed_name != info.claimed_name);
                    self.gone.insert(0, (info, now_ms()));
                    self.gone.truncate(GONE);
                }
            }
            Event::Requested(request) => {
                let known = self.waiting.iter().any(
                    |waiting| matches!(waiting, Waiting::Request(old) if old.id == request.id),
                );
                if !known {
                    self.waiting.push(Waiting::Request(request));
                    cx.emit(AgentsEvent::Asked);
                }
            }
            Event::RequestClosed { id, .. } => self.forget_request(id),
            Event::ConnectQuestion(question) => {
                self.waiting.push(Waiting::Question(question));
                cx.emit(AgentsEvent::Asked);
            }
            Event::ConnectQuestionClosed { id, .. } => self.forget_question(id),
            Event::Journal(entry) => {
                if entry.unasked.is_some_and(|it| !it.action.only_reads()) {
                    cx.emit(AgentsEvent::Acted(Box::new(entry.clone())));
                }
                self.journal.push_front(entry);
                self.journal.truncate(JOURNAL);
                if let Some(old) = self.journal.get_mut(RECORDS) {
                    old.record = None;
                }
            }
            Event::Records(records) => {
                for entry in &mut self.journal {
                    if entry.record.is_none() {
                        entry.record = records.get(&entry.reply).cloned();
                    }
                }
            }
            Event::JournalCleared => self.journal.clear(),
            Event::RulesChanged => self.rules = self.broker.rules(),
            // Only the phone needs to know how a request ended.
            Event::Finished { .. } => {}
            // Asked from the broker whenever they are shown.
            Event::PassesChanged => {}
            Event::Stopped => self.stopped = true,
            Event::Resumed => self.stopped = false,
        }
        cx.notify();
    }

    fn forget_request(&mut self, id: RequestId) {
        // The question of the system goes away with its request.
        if self.is_confirming(id) {
            self.confirming = None;
        }
        self.waiting
            .retain(|waiting| !matches!(waiting, Waiting::Request(request) if request.id == id));
    }

    fn forget_question(&mut self, id: QuestionId) {
        self.waiting
            .retain(|waiting| !matches!(waiting, Waiting::Question(question) if question.id == id));
    }

    pub fn telegram(&self) -> Option<&Telegram> {
        self.telegram.as_ref()
    }

    pub fn telegram_status(&self) -> &Status {
        &self.telegram_status
    }

    pub fn broker(&self) -> &Broker {
        &self.broker
    }

    /// Why agents cannot reach this window, if they cannot.
    pub fn problem(&self) -> Option<&SharedString> {
        self.problem.as_ref()
    }

    pub fn waiting(&self) -> &[Waiting] {
        &self.waiting
    }

    /// What the card shows: the oldest that can be answered here. A question of
    /// the system about a saved password is answered elsewhere and holds
    /// nobody up.
    pub(crate) fn front(&self) -> Option<&Waiting> {
        let elsewhere = |waiting: &&Waiting| matches!(waiting, Waiting::Question(question) if question.ask == ConnectAsk::Store);
        let here = self.waiting.iter().find(|waiting| !elsewhere(waiting));
        here.or_else(|| self.waiting.first())
    }

    /// Connected agents.
    pub fn agents(&self) -> &[AgentInfo] {
        &self.agents
    }

    /// Agents that have left, with the time in Unix milliseconds.
    pub fn gone(&self) -> &[(AgentInfo, u64)] {
        &self.gone
    }

    /// Newest first.
    pub fn journal(&self) -> impl Iterator<Item = &JournalEntry> {
        self.journal.iter()
    }

    /// Whether what agents get back is saved, encrypted, for a month.
    pub fn keep_replies(&self, on: bool) {
        self.broker.keep_replies(on);
    }

    pub fn rules(&self) -> &[Rule] {
        &self.rules
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    pub fn setup_lines(&self) -> SetupLines {
        setup_lines(&self.exe)
    }

    /// Hosts agents can see.
    pub fn visible_hosts(&self) -> Vec<Host> {
        let hosts = self.shared.hosts.lock().unwrap();
        hosts
            .iter()
            .filter(|host| host.agent_access() != AgentAccess::None)
            .cloned()
            .collect()
    }

    pub fn host_name(&self, id: &str) -> Option<String> {
        let hosts = self.shared.hosts.lock().unwrap();
        hosts
            .iter()
            .find(|host| host.id == id)
            .map(|host| host.name.clone())
    }

    /// Call after every change of the hosts: permissions of hosts that were
    /// removed, hidden or made production stop at once.
    pub fn set_hosts(&mut self, hosts: Vec<Host>, cx: &mut Context<Self>) {
        let visible = |id: &str| {
            let host = hosts.iter().find(|host| host.id == id);
            host.is_some_and(|host| host.agent_access() != AgentAccess::None)
        };
        // A host that comes back later starts without old permissions.
        let stale: Vec<String> = self
            .broker
            .rules()
            .into_iter()
            .map(|rule| rule.host_id)
            .filter(|id| !visible(id))
            .collect();
        *self.shared.hosts.lock().unwrap() = hosts;
        self.broker.hosts_changed();
        for id in stale {
            self.broker.revoke_host(&id);
        }
        self.rules = self.broker.rules();
        cx.notify();
    }

    /// How to read the terminal the window has open for a host. The
    /// snapshot's `target` must come from that tab's `Session::target`.
    pub fn set_screen(
        &mut self,
        screen: impl Fn(&str, &App) -> Option<TerminalSnapshot> + 'static,
    ) {
        self.screen = Some(Box::new(screen));
    }

    /// While on, allowing a request to a production host asks `confirm` first,
    /// every time.
    pub fn require_person(&mut self, on: bool) {
        self.broker.require_person(on);
    }

    /// How to ask, see [`Agents::require_person`]. Without it such requests
    /// can only be denied.
    pub fn set_confirm(
        &mut self,
        confirm: impl Fn(Allow, &str, &mut App) -> Task<Result<(), SharedString>> + 'static,
    ) {
        self.confirm = Some(Rc::new(confirm));
    }

    /// The system asks the person about this request now.
    pub fn is_confirming(&self, id: RequestId) -> bool {
        self.confirming.as_ref().is_some_and(|(at, _)| *at == id)
    }

    /// Why this request was not confirmed the last time.
    pub fn unconfirmed(&self, id: RequestId) -> Option<&SharedString> {
        let (at, why) = self.unconfirmed.as_ref()?;
        (*at == id).then_some(why)
    }

    /// `Ok` also when the answer now depends on the system's question.
    pub fn approve(&mut self, id: RequestId, cx: &mut Context<Self>) -> Result<(), DecisionError> {
        match self.broker.approve(id) {
            Err(DecisionError::Unconfirmed) => self.ask_person(id, None, cx),
            result => self.decided(id, |_| result, cx),
        }
    }

    /// Lets the agent of this request do everything on its production host for
    /// `term`. `Ok` also when it now depends on the system's question.
    pub fn approve_for(
        &mut self,
        id: RequestId,
        term: Duration,
        cx: &mut Context<Self>,
    ) -> Result<(), DecisionError> {
        match self.broker.approve_for(id, term) {
            Err(DecisionError::Unconfirmed) => self.ask_person(id, Some(term), cx),
            result => self.decided(id, |_| result, cx),
        }
    }

    /// Temporary permissions that hold right now, oldest first.
    pub fn passes(&self) -> Vec<Pass> {
        self.broker.passes()
    }

    pub fn take_back(&mut self, id: PassId, cx: &mut Context<Self>) {
        self.broker.take_back(id);
        cx.notify();
    }

    fn host_now(&self, id: &str) -> Option<Host> {
        let hosts = self.shared.hosts.lock().unwrap();
        hosts.iter().find(|host| host.id == id).cloned()
    }

    /// `term` is the one of a temporary permission. It is fixed here, before
    /// the question: nothing that happens on the screen meanwhile changes it.
    fn ask_person(
        &mut self,
        id: RequestId,
        term: Option<Duration>,
        cx: &mut Context<Self>,
    ) -> Result<(), DecisionError> {
        if self.is_confirming(id) {
            return Ok(());
        }
        let request = self.waiting.iter().find_map(|waiting| match waiting {
            Waiting::Request(request) if request.id == id => Some(request),
            _ => None,
        });
        let request = request.ok_or(DecisionError::Gone)?;
        let host = self
            .host_now(&request.host_id)
            .ok_or(DecisionError::HostChanged)?;
        let confirm = match &self.confirm {
            Some(confirm) if self.confirming.is_none() => confirm.clone(),
            _ => return Err(DecisionError::Unconfirmed),
        };
        let what = term.map_or(Allow::Once(request.action), Allow::ForTime);
        let question = confirm(what, &request.host_name, cx);
        self.unconfirmed = None;
        let task = cx.spawn(async move |this, cx| {
            let answer = question.await;
            this.update(cx, |this, cx| this.answered(id, term, &host, answer, cx))
                .ok();
        });
        self.confirming = Some((id, task));
        cx.notify();
        Ok(())
    }

    /// The person may have taken minutes: only the request that was asked
    /// about, to the host that was named, is allowed.
    fn answered(
        &mut self,
        id: RequestId,
        term: Option<Duration>,
        asked: &Host,
        answer: Result<(), SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.confirming = None;
        let same = self
            .host_now(&asked.id)
            .is_some_and(|host| same_host(asked, &host));
        let refused = match answer {
            Ok(()) if same => self
                .decided(
                    id,
                    |broker| match term {
                        Some(term) => broker.approve_for_confirmed(id, term),
                        None => broker.approve_confirmed(id),
                    },
                    cx,
                )
                .err()
                .filter(|error| *error != DecisionError::Gone)
                .map(|error| error.to_string().into()),
            Ok(()) => Some(t!("хост за это время изменился").into()),
            Err(why) => Some(why),
        };
        self.unconfirmed = refused.map(|why| (id, why));
        cx.notify();
    }

    pub fn deny(&mut self, id: RequestId, cx: &mut Context<Self>) -> Result<(), DecisionError> {
        self.decided(id, |broker| broker.deny(id), cx)
    }

    pub fn allow_always(
        &mut self,
        id: RequestId,
        cx: &mut Context<Self>,
    ) -> Result<(), DecisionError> {
        self.decided(id, |broker| broker.allow_always(id).map(|_| ()), cx)
    }

    fn decided(
        &mut self,
        id: RequestId,
        decide: impl FnOnce(&Broker) -> Result<(), DecisionError>,
        cx: &mut Context<Self>,
    ) -> Result<(), DecisionError> {
        let result = decide(&self.broker);
        // A refused "always" leaves the request waiting for a plain answer.
        let still_waits = matches!(
            result,
            Err(DecisionError::Production
                | DecisionError::WriteFile
                | DecisionError::NotSaved
                | DecisionError::NotProduction
                | DecisionError::BadTerm
                | DecisionError::Unconfirmed)
        );
        if !still_waits {
            self.forget_request(id);
            // A temporary permission lets others through with this one: they
            // must not come to the card for a moment.
            let pending = self.broker.pending();
            let over = self.waiting.iter().filter_map(|waiting| match waiting {
                Waiting::Request(request) => Some(request.id),
                Waiting::Question(_) => None,
            });
            let over: Vec<RequestId> = over
                .filter(|id| pending.iter().all(|request| request.id != *id))
                .collect();
            for id in over {
                self.forget_request(id);
            }
        }
        self.rules = self.broker.rules();
        cx.notify();
        result
    }

    pub fn answer(&mut self, id: QuestionId, answer: ConnectAnswer, cx: &mut Context<Self>) {
        self.broker.answer_connect(id, answer);
        self.forget_question(id);
        cx.notify();
    }

    pub fn stop_all(&mut self, cx: &mut Context<Self>) {
        self.broker.stop_all();
        self.stopped = true;
        cx.notify();
    }

    pub fn resume(&mut self, cx: &mut Context<Self>) {
        self.broker.resume();
        self.stopped = false;
        cx.notify();
    }

    pub fn revoke(&mut self, rule_id: &str, cx: &mut Context<Self>) {
        self.broker.revoke(rule_id);
        self.rules = self.broker.rules();
        cx.notify();
    }
}
