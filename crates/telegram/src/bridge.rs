//! One task that keeps the messages on the phone in step with what waits on
//! the computer, and reads what the person sends back.

use crate::api::{Api, ApiError, Server, Token};
use crate::message::{self, Text};
use crate::{Command, Config, Key, OnPhone, Problem, Stage, Status, Vault};
use boxfish_core::secrets::waits_text;
use boxfish_mcp::{
    Action, Broker, Closing, ConnectAsk, ConnectQuestion, DecisionError, Event, Events, Finish,
    PhoneDesk, Request,
};
use ring::rand::{SecureRandom as _, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

/// Codes a person may get wrong while pairing.
const TRIES: u32 = 5;
/// How long a call other than the long poll may take.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long Telegram holds a poll open, in seconds.
const POLL: u64 = 25;
/// The longest name of a computer.
const COMPUTER: usize = 40;

/// What the protected store holds, all of it.
#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    token: String,
    /// The paired person; in a private chat the chat has the same number.
    person: i64,
    bot: String,
    computer: String,
    send: bool,
    away_only: bool,
}

/// What the store was asked to do, and how it went.
enum Stored {
    Loaded(Result<Option<String>, ()>),
    /// The first save of a new connection, which exists only once it is kept.
    Paired(Box<Saved>, Api, Result<(), ()>),
    Kept(Result<(), ()>),
    Forgotten(Box<Saved>, Result<(), ()>),
}

impl Saved {
    fn text(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

struct Pairing {
    api: Api,
    token: Token,
    bot: String,
    computer: String,
    code: String,
    until: SystemTime,
    wrong: u32,
}

enum Polled {
    Updates(Vec<Value>),
    Failed(ApiError),
}

struct Poller {
    task: JoinHandle<()>,
    updates: mpsc::Receiver<Polled>,
}

impl Drop for Poller {
    fn drop(&mut self) {
        self.task.abort();
    }
}

enum What {
    Request(Box<Request>),
    Question(Box<ConnectQuestion>),
}

enum View {
    Waiting,
    /// The second tap of a production request is asked for.
    Confirm,
    /// Allowed, and then what came of it.
    Allowed {
        line: String,
        end: Option<String>,
    },
    /// Over in any other way.
    Over(String),
}

struct Item {
    what: What,
    view: View,
    /// The message on the phone, once it is there.
    message: Option<i64>,
    /// The message no longer says what `view` does.
    dirty: bool,
    /// Telegram refused this one; saying it again would not help.
    refused: bool,
    until: Option<SystemTime>,
}

impl Item {
    fn new(what: What) -> Self {
        Self {
            what,
            view: View::Waiting,
            message: None,
            dirty: false,
            refused: false,
            until: None,
        }
    }

    fn is_over(&self) -> bool {
        matches!(
            self.view,
            View::Over(_) | View::Allowed { end: Some(_), .. }
        )
    }

    /// An allowed request that has not ended.
    fn runs_on(&self, host_id: &str) -> bool {
        matches!(&self.what, What::Request(request) if request.host_id == host_id)
            && matches!(self.view, View::Allowed { end: None, .. })
    }

    fn is_waiting(&self) -> bool {
        matches!(self.view, View::Waiting | View::Confirm)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Press {
    Allow,
    Yes,
    Back,
    Deny,
}

/// A button that works once.
struct Button {
    key: Key,
    press: Press,
}

pub(crate) struct Bridge {
    events: Events,
    desk: PhoneDesk,
    config: Config,
    tell: watch::Sender<Status>,
    random: SystemRandom,
    saved: Option<Saved>,
    /// The one call to the store under way. Commands wait for its end, events
    /// and the phone do not.
    storing: Option<JoinHandle<Stored>>,
    /// When the store was asked the last time.
    asked: Instant,
    later: VecDeque<Command>,
    /// `Opening` or `Locked` as long as it is not known what is saved.
    unopened: Option<Stage>,
    pairing: Option<Pairing>,
    checking: bool,
    poller: Option<Poller>,
    items: BTreeMap<Key, Item>,
    /// By the value a press sends back.
    buttons: HashMap<String, Button>,
    /// Nothing is sent before this.
    quiet: Instant,
    failures: u32,
    poll_problem: Option<Problem>,
    send_problem: Option<Problem>,
    /// About the last command.
    problem: Option<Problem>,
    tested: bool,
}

impl Bridge {
    pub(crate) fn new(
        broker: &Broker,
        desk: PhoneDesk,
        config: Config,
        tell: watch::Sender<Status>,
    ) -> Self {
        // Subscribed before the snapshot, so nothing falls between the two.
        let events = broker.subscribe();
        let items = broker
            .pending()
            .into_iter()
            .map(|request| {
                let key = Key::Request(request.id);
                (key, Item::new(What::Request(Box::new(request))))
            })
            .collect();
        Self {
            events,
            desk,
            config,
            tell,
            random: SystemRandom::new(),
            saved: None,
            storing: None,
            asked: Instant::now(),
            later: VecDeque::new(),
            unopened: None,
            pairing: None,
            checking: false,
            poller: None,
            items,
            buttons: HashMap::new(),
            quiet: Instant::now(),
            failures: 0,
            poll_problem: None,
            send_problem: None,
            problem: None,
            tested: false,
        }
    }

    pub(crate) async fn run(mut self, mut commands: mpsc::UnboundedReceiver<Command>) {
        self.load();
        loop {
            while self.storing.is_none()
                && let Some(command) = self.later.pop_front()
            {
                self.command(command).await;
            }
            // What has already happened is heard before anything is sent.
            while let Some(event) = self.events.try_recv() {
                self.event(event);
            }
            self.expire_code();
            self.sync().await;
            self.publish();
            let tick = self.pairing.is_some()
                || self.saved.as_ref().is_some_and(|saved| saved.send) && !self.items.is_empty();
            let opening = self.unopened == Some(Stage::Opening);
            let silent = (self.asked + self.config.timing.store).into();
            let poller = &mut self.poller;
            let storing = &mut self.storing;
            tokio::select! {
                command = commands.recv() => match command {
                    Some(command) => self.later.push_back(command),
                    // The window is gone.
                    None => return,
                },
                event = self.events.recv() => match event {
                    Some(event) => self.event(event),
                    None => return,
                },
                polled = async {
                    match poller {
                        Some(poller) => poller.updates.recv().await,
                        None => std::future::pending().await,
                    }
                } => match polled {
                    Some(polled) => self.polled(polled).await,
                    None => self.poller = None,
                },
                stored = async {
                    match storing {
                        Some(work) => work.await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.storing = None;
                    self.stored(stored).await;
                }
                _ = tokio::time::sleep_until(silent), if opening && self.problem.is_none() => {
                    self.problem = Some(Problem::VaultSilent);
                }
                _ = tokio::time::sleep(self.config.timing.tick), if tick => {}
            }
        }
    }

    fn publish(&self) {
        let stage = match (&self.pairing, &self.saved) {
            _ if self.checking => Stage::Checking,
            (None, None) if self.unopened.is_some() => self.unopened.clone().unwrap_or_default(),
            (Some(pairing), _) => Stage::Code {
                bot: pairing.bot.clone(),
                code: pairing.code.clone(),
                until: pairing.until,
            },
            (None, Some(saved)) => Stage::Connected {
                bot: saved.bot.clone(),
                computer: saved.computer.clone(),
                send: saved.send,
                away_only: saved.away_only,
            },
            (None, None) => Stage::Off,
        };
        let problem = self.problem.or(self.poll_problem).or(self.send_problem);
        let status = Status {
            stage,
            problem,
            tested: self.tested,
            waiting: self.on_phone(problem.is_none()),
        };
        self.tell.send_if_modified(|old| {
            let changed = *old != status;
            if changed {
                *old = status;
            }
            changed
        });
    }

    /// Which of what waits is on the phone, and which will be. Nothing is
    /// promised while something is wrong with Telegram.
    fn on_phone(&self, well: bool) -> BTreeMap<Key, OnPhone> {
        let Some(saved) = self.saved.as_ref().filter(|saved| saved.send) else {
            return BTreeMap::new();
        };
        let later = well && saved.away_only;
        self.items
            .iter()
            .filter(|(_, item)| item.is_waiting())
            .filter_map(|(key, item)| match item.message {
                Some(_) => Some((*key, OnPhone::Sent)),
                None if self.told_by_request(*key) => Some((*key, OnPhone::Sent)),
                None => (later && !item.refused).then_some((*key, OnPhone::Later)),
            })
            .collect()
    }

    /// Asks the store for what is saved, as long as it takes.
    fn load(&mut self) {
        self.unopened = Some(Stage::Opening);
        self.store(|vault| Stored::Loaded(vault.load()));
    }

    fn save(&mut self) {
        if let Some(saved) = &self.saved {
            let text = saved.text();
            self.store(move |vault| Stored::Kept(vault.save(&text)));
        }
    }

    /// One call at a time: only a command or a new pairing makes one, and
    /// neither happens while another is under way.
    fn store(&mut self, work: impl FnOnce(&dyn Vault) -> Stored + Send + 'static) {
        let vault = self.config.vault.clone();
        self.asked = Instant::now();
        self.storing = Some(tokio::task::spawn_blocking(move || work(&*vault)));
    }

    async fn stored(&mut self, stored: Result<Stored, tokio::task::JoinError>) {
        self.checking = false;
        self.problem = None;
        match stored {
            Ok(Stored::Loaded(Ok(text))) => {
                self.unopened = None;
                // A damaged entry is as good as none: the person connects again.
                self.saved = text.and_then(|text| serde_json::from_str(&text).ok());
                self.listen(None);
            }
            Ok(Stored::Loaded(Err(()))) => {
                self.unopened = Some(Stage::Locked);
                self.problem = Some(Problem::VaultRefused);
            }
            Ok(Stored::Paired(saved, api, Ok(()))) => self.paired(*saved, api).await,
            Ok(Stored::Paired(_, _, Err(()))) => {
                self.poller = None;
                self.problem = Some(Problem::Vault);
            }
            Ok(Stored::Forgotten(saved, Err(()))) => {
                self.saved = Some(*saved);
                self.listen(None);
                self.problem = Some(Problem::Vault);
            }
            Ok(Stored::Kept(Ok(())) | Stored::Forgotten(_, Ok(()))) => {}
            Ok(Stored::Kept(Err(()))) | Err(_) => self.problem = Some(Problem::Vault),
        }
    }

    fn api(&self) -> Option<(Api, i64)> {
        let saved = self.saved.as_ref()?;
        let token = Token::new(&saved.token)?;
        let server: Server = self.config.server.clone();
        Some((Api::new(server, token), saved.person))
    }

    /// Starts the long poll, if sending is on. `offset` is `None` when what
    /// was sent to the bot before now must be thrown away first.
    fn listen(&mut self, offset: Option<i64>) {
        self.poller = None;
        self.poll_problem = None;
        if !self.saved.as_ref().is_some_and(|saved| saved.send) {
            return;
        }
        if let Some((api, _)) = self.api() {
            self.poller = Some(poller(api, offset, self.config.timing.retry));
        }
    }

    // ---- the person at the computer ----

    async fn command(&mut self, command: Command) {
        if self.unopened.is_some() {
            // What is saved is not known: nothing is written over it.
            if matches!(command, Command::Retry) {
                self.problem = None;
                self.load();
            }
            return;
        }
        self.problem = None;
        self.tested = false;
        match command {
            Command::Retry => {}
            Command::Setup { token, computer } => self.setup(&token, &computer).await,
            Command::Cancel => {
                if self.pairing.take().is_some() {
                    self.poller = None;
                    self.poll_problem = None;
                }
            }
            Command::Send(on) => {
                let Some(saved) = &mut self.saved else {
                    return;
                };
                if saved.send == on {
                    return;
                }
                if !on {
                    self.take_back().await;
                }
                if let Some(saved) = &mut self.saved {
                    saved.send = on;
                }
                self.save();
                self.send_problem = None;
                self.quiet = Instant::now();
                self.listen(None);
            }
            Command::AwayOnly(on) => {
                if let Some(saved) = &mut self.saved {
                    saved.away_only = on;
                    self.save();
                }
            }
            Command::Test => self.test().await,
            Command::Disconnect => {
                self.take_back().await;
                self.pairing = None;
                self.poller = None;
                self.poll_problem = None;
                self.send_problem = None;
                let Some(saved) = self.saved.take() else {
                    return;
                };
                self.checking = true;
                self.store(|vault| Stored::Forgotten(Box::new(saved), vault.delete()));
            }
        }
    }

    async fn setup(&mut self, token: &str, computer: &str) {
        if self.saved.is_some() {
            return;
        }
        self.pairing = None;
        self.poller = None;
        self.poll_problem = None;
        let Some(token) = Token::new(token) else {
            self.problem = Some(Problem::TokenShape);
            return;
        };
        let computer = boxfish_mcp::reveal(computer.trim()).text.replace('\n', " ");
        let computer: String = match computer.is_empty() {
            true => self.config.computer.clone(),
            false => computer,
        }
        .chars()
        .take(COMPUTER)
        .collect();
        self.checking = true;
        self.publish();
        let api = Api::new(self.config.server.clone(), token.clone());
        let asked = async {
            let me = api.call("getMe", json!({}), PATIENCE).await?;
            let bot = me["username"].as_str().unwrap_or_default().to_string();
            // What was written to the bot before now pairs nobody.
            let offset = drain(&api).await?;
            Ok::<_, ApiError>((bot, offset))
        }
        .await;
        self.checking = false;
        let (bot, offset) = match asked {
            Ok(found) => found,
            Err(error) => {
                self.problem = Some(match error {
                    ApiError::Unauthorized => Problem::BadToken,
                    error => problem(error),
                });
                return;
            }
        };
        let Some(code) = self.code() else {
            self.problem = Some(Problem::Refused);
            return;
        };
        self.poller = Some(poller(api.clone(), Some(offset), self.config.timing.retry));
        self.pairing = Some(Pairing {
            api,
            token,
            bot,
            computer,
            code,
            until: SystemTime::now() + self.config.timing.code,
            wrong: 0,
        });
    }

    fn random(&self) -> Option<[u8; 16]> {
        let mut bytes = [0; 16];
        self.random.fill(&mut bytes).ok()?;
        Some(bytes)
    }

    /// Six digits, each value as likely as any other.
    fn code(&self) -> Option<String> {
        const VALUES: u128 = 1_000_000;
        // 2^128 is so far above that the remainder favours nobody.
        let number = u128::from_le_bytes(self.random()?) % VALUES;
        Some(format!("{number:06}"))
    }

    fn expire_code(&mut self) {
        if self
            .pairing
            .as_ref()
            .is_some_and(|pairing| SystemTime::now() >= pairing.until)
        {
            self.end_pairing(Problem::CodeExpired);
        }
    }

    fn end_pairing(&mut self, why: Problem) {
        self.pairing = None;
        self.poller = None;
        self.poll_problem = None;
        self.problem = Some(why);
    }

    async fn test(&mut self) {
        let Some((api, person)) = self.api() else {
            return;
        };
        let computer = self.saved.as_ref().map(|saved| saved.computer.as_str());
        let mut text = Text::default();
        text.plain(t!("Проверка: это Boxfish на компьютере"))
            .plain(" ")
            .code(computer.unwrap_or_default());
        match api.call("sendMessage", body(person, &text), PATIENCE).await {
            Ok(_) => {
                self.tested = true;
                self.send_problem = None;
            }
            Err(error) => self.problem = Some(problem(error)),
        }
    }

    // ---- the broker ----

    fn event(&mut self, event: Event) {
        let now = || message::clock(SystemTime::now());
        match event {
            Event::Requested(request) => {
                let key = Key::Request(request.id);
                self.items
                    .entry(key)
                    .or_insert_with(|| Item::new(What::Request(request)));
            }
            Event::ConnectQuestion(question) => {
                let key = Key::Question(question.id);
                if question.ask == ConnectAsk::Store {
                    self.rewrite_allowed(&question.host_id);
                }
                self.items.insert(key, Item::new(What::Question(question)));
            }
            Event::ConnectQuestionClosed { id, answered } => {
                let key = Key::Question(id);
                let line = match self.store_host(key) {
                    None => t!("Вопрос закрыт в {time}", time = now()),
                    Some(host) => {
                        self.rewrite_allowed(&host);
                        match answered {
                            true => t!("✅ Ответ получен в {time}", time = now()),
                            false => t!(
                                "⌛ Boxfish перестал ждать в {time} и не выполнил запрос агента",
                                time = now()
                            ),
                        }
                    }
                };
                self.over(key, line);
            }
            Event::RequestClosed { id, how } => {
                let key = Key::Request(id);
                // What a press on the phone did is already written.
                if !self.items.get(&key).is_some_and(Item::is_waiting) {
                    return;
                }
                let time = now();
                let line: String = match how {
                    Closing::Approved => {
                        return self
                            .allowed(key, t!("✅ Разрешено на компьютере в {time}", time = time));
                    }
                    Closing::AllowedAlways => {
                        return self.allowed(
                            key,
                            t!("✅ Разрешено навсегда на компьютере в {time}", time = time),
                        );
                    }
                    Closing::AllowedForTime(_) => {
                        return self.allowed(
                            key,
                            t!("✅ Разрешено на время на компьютере в {time}", time = time),
                        );
                    }
                    Closing::Denied => t!("❌ Отклонено на компьютере в {time}", time = time),
                    Closing::Expired => t!("⌛ Срок ожидания истёк в {time}", time = time),
                    Closing::AgentCancelled => t!("Агент отозвал запрос в {time}", time = time),
                    Closing::AgentGone => t!("Агент отключился в {time}", time = time),
                    Closing::Stopped => {
                        t!("Остановлено кнопкой «Остановить всё» в {time}", time = time)
                    }
                    Closing::HostGone => t!(
                        "Запрос снят в {time}: хост удалён или скрыт от агентов",
                        time = time
                    ),
                    Closing::HostChanged => {
                        t!("Запрос снят в {time}: хост изменился", time = time)
                    }
                };
                self.over(key, line);
            }
            Event::Finished { id, end } => self.finished(Key::Request(id), &end),
            _ => {}
        }
    }

    /// The host of a question about the store of saved secrets.
    fn store_host(&self, key: Key) -> Option<String> {
        match &self.items.get(&key)?.what {
            What::Question(question) if question.ask == ConnectAsk::Store => {
                Some(question.host_id.clone())
            }
            _ => None,
        }
    }

    /// The system asks the person whether Boxfish may have the saved password
    /// of this host.
    fn store_asks(&self, host_id: &str) -> bool {
        self.items.iter().any(|(key, item)| {
            item.is_waiting() && self.store_host(*key).as_deref() == Some(host_id)
        })
    }

    /// The messages that say an allowed request of this host is under way must
    /// say what holds it up, or no longer say it.
    fn rewrite_allowed(&mut self, host_id: &str) {
        for item in self.items.values_mut() {
            item.dirty |= item.message.is_some() && item.runs_on(host_id);
        }
    }

    /// Whether the phone learns of this question from the message of a request
    /// it allowed. A second message would say the same.
    fn told_by_request(&self, key: Key) -> bool {
        self.store_host(key).is_some_and(|host| {
            let mut items = self.items.values();
            items.any(|item| item.message.is_some() && item.runs_on(&host))
        })
    }

    fn change(&mut self, key: Key, view: View) {
        if let Some(item) = self.items.get_mut(&key) {
            item.view = view;
            item.dirty = item.message.is_some();
        }
        // Its buttons are of no more use.
        self.buttons.retain(|_, button| button.key != key);
    }

    fn over(&mut self, key: Key, line: String) {
        self.change(key, View::Over(line));
    }

    fn allowed(&mut self, key: Key, line: String) {
        self.change(key, View::Allowed { line, end: None });
    }

    fn finished(&mut self, key: Key, end: &Finish) {
        let Some(item) = self.items.get_mut(&key) else {
            return;
        };
        let What::Request(request) = &item.what else {
            return;
        };
        let text = message::finish(request.action, end);
        if let View::Allowed { end, .. } = &mut item.view {
            *end = Some(text);
            item.dirty = item.message.is_some();
        }
    }

    // ---- the messages ----

    /// Sends what should be on the phone and is not, and corrects what is.
    async fn sync(&mut self) {
        let sending = self.saved.as_ref().filter(|saved| saved.send);
        let Some(away_only) = sending.map(|saved| saved.away_only) else {
            // Nothing is kept for later of what ended unsent.
            self.items.retain(|_, item| !item.is_over());
            return;
        };
        self.items
            .retain(|_, item| !item.is_over() || item.message.is_some() && item.dirty);
        let mut away = None;
        let keys: Vec<Key> = self.items.keys().copied().collect();
        for key in keys {
            if Instant::now() < self.quiet {
                return;
            }
            let Some(item) = self.items.get(&key) else {
                continue;
            };
            match item.message {
                Some(_) if item.dirty => self.edit(key).await,
                None if !item.refused && !item.is_over() && !self.told_by_request(key) => {
                    let away = *away.get_or_insert_with(|| !away_only || (self.config.away)());
                    if away {
                        self.send(key).await;
                    }
                }
                _ => {}
            }
        }
    }

    /// The text of a message and its buttons, which are new every time.
    fn render(&mut self, key: Key) -> Option<(Text, Value, Vec<String>)> {
        let saved = self.saved.as_ref()?;
        let item = self.items.get(&key)?;
        let mut computer_only = false;
        let mut text = match &item.what {
            What::Request(request) => {
                let (text, only) = message::request(request, &saved.computer);
                computer_only = only;
                text
            }
            What::Question(question) => message::question(question, &saved.computer),
        };
        text.plain("\n");
        let mut row: Vec<(&str, Press)> = Vec::new();
        match (&item.view, &item.what) {
            (View::Waiting, What::Request(request)) => {
                if computer_only {
                    text.plain(t!("Разрешить можно только на компьютере"))
                        .plain("\n");
                } else {
                    let allow = match request.action {
                        Action::DockerStart => t!("Запустить"),
                        Action::DockerStop => t!("Остановить##docker"),
                        Action::DockerRestart => t!("Перезапустить"),
                        _ => t!("Разрешить"),
                    };
                    row.push((allow, Press::Allow));
                }
                row.push((t!("Отклонить"), Press::Deny));
                if let Some(until) = item.until {
                    let time = message::clock(until);
                    text.plain(&t!("Ждёт ответа до {time}", time = time));
                }
            }
            (View::Confirm, What::Request(request)) => {
                let question = match request.action {
                    Action::RunCommand => t!("Это боевой сервер. Выполнить команду?"),
                    _ => t!("Это боевой сервер. Точно разрешить?"),
                };
                text.bold(question);
                row.push((t!("Да, выполнить"), Press::Yes));
                row.push((t!("Назад"), Press::Back));
            }
            (View::Allowed { line, end }, what) => {
                text.plain(line).plain("\n");
                match (end, what) {
                    (Some(end), _) => text.plain(end),
                    (None, What::Request(request)) if self.store_asks(&request.host_id) => {
                        let text = text.bold(waits_text());
                        // Only macOS asks something that can be answered.
                        match cfg!(target_os = "macos") {
                            true => text
                                .plain("\n")
                                .plain(t!("Ответить можно только на компьютере.")),
                            false => text,
                        }
                    }
                    _ => text.plain(t!("Выполняется…")),
                };
            }
            (View::Over(line), _) => {
                text.plain(line);
            }
            (_, What::Question(_)) => {}
        }

        let mut made = Vec::new();
        let mut buttons = Vec::new();
        for (label, press) in row {
            let value: String = self
                .random()?
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            let icon = match press {
                Press::Allow => "✅ ",
                Press::Deny => "❌ ",
                Press::Yes | Press::Back => "",
            };
            buttons.push(json!({"text": format!("{icon}{label}"), "callback_data": value}));
            self.buttons.insert(value.clone(), Button { key, press });
            made.push(value);
        }
        let rows = match buttons.is_empty() {
            true => json!([]),
            false => json!([buttons]),
        };
        Some((text, json!({"inline_keyboard": rows}), made))
    }

    async fn send(&mut self, key: Key) {
        let Some((api, person)) = self.api() else {
            return;
        };
        let until = match key {
            Key::Request(id) => match self.desk.deadline(id) {
                Some(until) => Some(until),
                // Over already: the event is on its way.
                None => return,
            },
            Key::Question(_) => None,
        };
        if let Some(item) = self.items.get_mut(&key) {
            item.until = until;
        }
        self.buttons.retain(|_, button| button.key != key);
        let Some((text, keyboard, made)) = self.render(key) else {
            return;
        };
        let mut body = body(person, &text);
        body["reply_markup"] = keyboard;
        match api.call("sendMessage", body, PATIENCE).await {
            Ok(sent) => {
                self.succeeded();
                if let Some(item) = self.items.get_mut(&key) {
                    item.message = sent["message_id"].as_i64();
                    item.dirty = false;
                }
                if let Key::Request(id) = key {
                    self.desk.delivered(id);
                }
            }
            Err(error) => {
                for value in made {
                    self.buttons.remove(&value);
                }
                if matches!(error, ApiError::Refused(_))
                    && let Some(item) = self.items.get_mut(&key)
                {
                    item.refused = true;
                }
                self.failed(error);
            }
        }
    }

    async fn edit(&mut self, key: Key) {
        let Some((api, person)) = self.api() else {
            return;
        };
        let Some(message) = self.items.get(&key).and_then(|item| item.message) else {
            return;
        };
        self.buttons.retain(|_, button| button.key != key);
        let Some((text, keyboard, made)) = self.render(key) else {
            return;
        };
        let mut body = body(person, &text);
        body["message_id"] = message.into();
        body["reply_markup"] = keyboard;
        match api.call("editMessageText", body, PATIENCE).await {
            Ok(_) => {
                self.succeeded();
                if let Some(item) = self.items.get_mut(&key) {
                    item.dirty = false;
                }
            }
            Err(error) => {
                for value in made {
                    self.buttons.remove(&value);
                }
                // A message the person deleted cannot be edited.
                if matches!(error, ApiError::Refused(_))
                    && let Some(item) = self.items.get_mut(&key)
                {
                    item.dirty = false;
                }
                self.failed(error);
            }
        }
    }

    fn succeeded(&mut self) {
        self.failures = 0;
        self.send_problem = None;
    }

    /// Holds further sending back for a while.
    fn failed(&mut self, error: ApiError) {
        self.send_problem = Some(problem(error));
        let units = match error {
            ApiError::Wait(seconds) => seconds,
            ApiError::Refused(_) => 1,
            ApiError::Blocked => 30,
            ApiError::Unauthorized => 600,
            _ => {
                self.failures = (self.failures + 1).min(7);
                (1 << (self.failures - 1)).min(60)
            }
        };
        let units = u32::try_from(units).unwrap_or(u32::MAX);
        self.quiet = Instant::now() + self.config.timing.retry.saturating_mul(units);
    }

    /// Removes the buttons of everything still open on the phone, before
    /// sending stops. Best effort: what is left there decides nothing.
    async fn take_back(&mut self) {
        let api = self.api().filter(|_| {
            let saved = self.saved.as_ref();
            saved.is_some_and(|saved| saved.send)
        });
        let keys: Vec<Key> = self.items.keys().copied().collect();
        for key in keys {
            let Some(item) = self.items.get_mut(&key) else {
                continue;
            };
            let Some(message) = item.message.take() else {
                continue;
            };
            let waiting = item.is_waiting();
            item.dirty = false;
            if waiting {
                item.view = View::Over(t!("Отправка в Telegram выключена на компьютере").into());
                if let Some((api, person)) = &api
                    && let Some((text, keyboard, _)) = self.render(key)
                {
                    let mut body = body(*person, &text);
                    body["message_id"] = message.into();
                    body["reply_markup"] = keyboard;
                    let _ = api.call("editMessageText", body, PATIENCE).await;
                }
                if let Some(item) = self.items.get_mut(&key) {
                    item.view = View::Waiting;
                }
                if let Key::Request(id) = key {
                    let _ = self.desk.step_back(id);
                }
            }
        }
        self.buttons.clear();
    }

    // ---- the person on the phone ----

    async fn polled(&mut self, polled: Polled) {
        match polled {
            Polled::Failed(error) => {
                self.poll_problem = Some(match (error, &self.pairing) {
                    (ApiError::Unauthorized, None) => Problem::Revoked,
                    (ApiError::Unauthorized, Some(_)) => Problem::BadToken,
                    (error, _) => problem(error),
                });
            }
            Polled::Updates(updates) => {
                self.poll_problem = None;
                // The line is back: nothing is held over from when it was not.
                if self.send_problem == Some(Problem::Offline) {
                    self.send_problem = None;
                    self.failures = 0;
                    self.quiet = Instant::now();
                }
                for update in updates {
                    // What the computer did meanwhile counts first.
                    while let Some(event) = self.events.try_recv() {
                        self.event(event);
                    }
                    if self.pairing.is_some() {
                        self.pair(&update).await;
                    } else if update["callback_query"].is_object() {
                        self.press(&update["callback_query"]).await;
                    }
                }
            }
        }
    }

    async fn pair(&mut self, update: &Value) {
        let message = &update["message"];
        let person = message["from"]["id"].as_i64();
        let private = message["chat"]["type"] == "private"
            && message["chat"]["id"].as_i64() == person
            && message["from"]["is_bot"] != true;
        let (Some(person), true, Some(text)) = (person, private, message["text"].as_str()) else {
            return;
        };
        let typed: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        // "/start" and small talk are not tries at the code.
        if typed.is_empty() || !typed.bytes().all(|b| b.is_ascii_digit()) {
            return;
        }
        self.expire_code();
        let Some(pairing) = &mut self.pairing else {
            return;
        };
        if typed != pairing.code {
            pairing.wrong += 1;
            if pairing.wrong >= TRIES {
                self.end_pairing(Problem::TooManyTries);
            }
            return;
        }
        let Some(pairing) = self.pairing.take() else {
            return;
        };
        let saved = Saved {
            token: pairing.token.secret().to_string(),
            person,
            bot: pairing.bot,
            computer: pairing.computer,
            send: true,
            away_only: true,
        };
        self.checking = true;
        self.store(move |vault| {
            let kept = vault.save(&saved.text());
            Stored::Paired(Box::new(saved), pairing.api, kept)
        });
    }

    /// The new connection is kept: it counts from now on.
    async fn paired(&mut self, saved: Saved, api: Api) {
        self.quiet = Instant::now();
        let mut text = Text::default();
        text.plain(t!(
            "✅ Подключено. Сюда будут приходить запросы агентов с компьютера"
        ))
        .plain(" ")
        .code(&saved.computer);
        let greeting = body(saved.person, &text);
        self.saved = Some(saved);
        if let Err(error) = api.call("sendMessage", greeting, PATIENCE).await {
            self.send_problem = Some(problem(error));
        }
    }

    /// A press counts only from the paired person, in their private chat, on
    /// a button Boxfish made for that message and has not used up.
    async fn press(&mut self, query: &Value) {
        let Some((api, person)) = self.api() else {
            return;
        };
        let chat = &query["message"]["chat"];
        if query["from"]["id"].as_i64() != Some(person)
            || chat["id"].as_i64() != Some(person)
            || chat["type"] != "private"
        {
            return;
        }
        let message = query["message"]["message_id"].as_i64();
        let value = query["data"].as_str().unwrap_or_default();
        let known = self
            .buttons
            .get(value)
            .map(|button| (button.key, button.press));
        let answer: &str = match known {
            None => {
                // Left over from an earlier run or an earlier step.
                let open = self.items.values().any(|item| item.message == message);
                if !open && let Some(message) = message {
                    let body = json!({"chat_id": person, "message_id": message});
                    let _ = api.call("editMessageReplyMarkup", body, PATIENCE).await;
                }
                t!("Эта кнопка больше не действует")
            }
            Some((key, press)) => {
                let item = self.items.get(&key);
                if message.is_none() || item.and_then(|item| item.message) != message {
                    return;
                }
                self.decide(key, press)
            }
        };
        let body = json!({"callback_query_id": query["id"], "text": answer});
        // Only stops the button from spinning; nothing waits for it.
        tokio::spawn(async move {
            let _ = api.call("answerCallbackQuery", body, PATIENCE).await;
        });
    }

    fn decide(&mut self, key: Key, press: Press) -> &'static str {
        let Key::Request(id) = key else {
            return "";
        };
        let Some(What::Request(request)) = self.items.get(&key).map(|item| &item.what) else {
            return "";
        };
        let production = request.production;
        let time = message::clock(SystemTime::now());
        let done = match press {
            Press::Allow if production => self.desk.first_tap(id).map(|()| {
                self.change(key, View::Confirm);
            }),
            Press::Allow | Press::Yes => self.desk.approve(id).map(|()| {
                let line = t!("✅ Разрешено с телефона в {time}", time = time);
                self.allowed(key, line);
            }),
            Press::Back => self.desk.step_back(id).map(|()| {
                self.change(key, View::Waiting);
            }),
            Press::Deny => self.desk.deny(id).map(|()| {
                let line = t!("❌ Отклонено с телефона в {time}", time = time);
                self.over(key, line);
            }),
        };
        match done {
            Ok(()) => "",
            // How it ended is on its way.
            Err(DecisionError::Gone) => t!("Запрос уже снят"),
            Err(error) => {
                self.change(key, View::Waiting);
                match error {
                    DecisionError::ComputerOnly => t!("Разрешить можно только на компьютере"),
                    _ => t!("Не получилось. Ответь на компьютере."),
                }
            }
        }
    }
}

fn body(person: i64, text: &Text) -> Value {
    json!({
        "chat_id": person,
        "text": text.text,
        "entities": text.entities(),
        "link_preview_options": {"is_disabled": true},
    })
}

fn problem(error: ApiError) -> Problem {
    match error {
        ApiError::Offline => Problem::Offline,
        ApiError::Unauthorized => Problem::Revoked,
        ApiError::Blocked => Problem::Blocked,
        ApiError::Conflict => Problem::Conflict,
        ApiError::Webhook => Problem::Webhook,
        ApiError::Wait(_) => Problem::TooMany,
        ApiError::Refused(_) => Problem::Refused,
    }
}

/// Throws away what waits at the bot and gives the offset to go on from.
async fn drain(api: &Api) -> Result<i64, ApiError> {
    let last = api
        .call("getUpdates", json!({"offset": -1, "timeout": 0}), PATIENCE)
        .await?;
    let last = last
        .as_array()
        .and_then(|list| list.last())
        .and_then(|update| update["update_id"].as_i64());
    Ok(last.map_or(0, |id| id + 1))
}

/// Long polling in a task of its own. It pauses after every failure and after
/// an answer that came at once with nothing, so it never spins.
fn poller(api: Api, offset: Option<i64>, unit: Duration) -> Poller {
    let (tell, updates) = mpsc::channel(4);
    let task = tokio::spawn(async move {
        let mut offset = offset;
        let mut failures = 0u32;
        loop {
            let asked = Instant::now();
            let answer = match offset {
                None => drain(&api).await.map(|next| {
                    offset = Some(next);
                    None
                }),
                Some(from) => {
                    let body = json!({
                        "offset": from,
                        "timeout": POLL,
                        "allowed_updates": ["message", "callback_query"],
                    });
                    let patience = Duration::from_secs(POLL + 10);
                    api.call("getUpdates", body, patience).await.map(Some)
                }
            };
            match answer {
                Ok(None) => failures = 0,
                Ok(Some(value)) => {
                    failures = 0;
                    let list = value.as_array().cloned().unwrap_or_default();
                    if let Some(last) = list.last().and_then(|u| u["update_id"].as_i64()) {
                        offset = Some(last + 1);
                    }
                    let empty = list.is_empty();
                    if tell.send(Polled::Updates(list)).await.is_err() {
                        return;
                    }
                    if empty && asked.elapsed() < unit {
                        tokio::time::sleep(unit).await;
                    }
                }
                Err(error) => {
                    if tell.send(Polled::Failed(error)).await.is_err() {
                        return;
                    }
                    let units = match error {
                        // Only a new connection helps.
                        ApiError::Unauthorized => return,
                        ApiError::Wait(seconds) => u32::try_from(seconds).unwrap_or(3600),
                        ApiError::Conflict | ApiError::Webhook => 30,
                        _ => {
                            failures = (failures + 1).min(7);
                            (1 << (failures - 1)).min(60)
                        }
                    };
                    tokio::time::sleep(unit.saturating_mul(units)).await;
                }
            }
        }
    });
    Poller { task, updates }
}
