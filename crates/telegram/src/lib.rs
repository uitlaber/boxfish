//! Answering agents from Telegram, with the person's own bot.
//!
//! [`Telegram`] listens to the broker's events and tells the phone about what
//! waits for the person. A press of a button goes to the broker's
//! [`PhoneDesk`](boxfish_mcp::PhoneDesk), which has the last word. Nothing
//! here can delay or lose a request on the computer: the broker never waits
//! for it.

#[macro_use]
extern crate boxfish_lang;

mod api;
pub mod away;
mod bridge;
mod message;
#[cfg(test)]
mod tests;
mod vault;

use boxfish_mcp::{Broker, QuestionId, RequestId};
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, watch};

pub use vault::{SystemVault, Vault};

/// How fast things happen; tests hurry.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// How often to look whether the person has left.
    pub tick: Duration,
    /// The unit of the pauses after a failure.
    pub retry: Duration,
    /// How long a pairing code works.
    pub code: Duration,
    /// When the store that has not answered yet is taken to ask the person.
    pub store: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            tick: Duration::from_secs(2),
            retry: Duration::from_secs(1),
            code: Duration::from_secs(5 * 60),
            store: Duration::from_secs(1),
        }
    }
}

pub struct Config {
    pub vault: Arc<dyn Vault>,
    pub away: Arc<dyn Fn() -> bool + Send + Sync>,
    pub timing: Timing,
    /// The name of this computer as the system calls it.
    pub computer: String,
    server: api::Server,
}

impl Config {
    /// The real bot server, store and keyboard.
    pub fn system() -> Self {
        Self {
            vault: Arc::new(SystemVault::for_current_data()),
            away: Arc::new(away::away),
            timing: Timing::default(),
            computer: computer_name(),
            server: api::Server::telegram(),
        }
    }

    /// Calls a stand-in on this computer instead of Telegram.
    #[cfg(any(test, feature = "test-api"))]
    pub fn local(mut self, port: u16) -> Self {
        self.server = api::Server::local(port);
        self
    }
}

fn computer_name() -> String {
    #[cfg(windows)]
    let name = std::env::var("COMPUTERNAME").ok();
    #[cfg(target_os = "macos")]
    let name = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok());
    #[cfg(not(any(windows, target_os = "macos")))]
    let name = std::env::var("HOSTNAME").ok();
    let name = name.unwrap_or_default().trim().to_string();
    match name.is_empty() {
        true => "Boxfish".into(),
        false => name,
    }
}

/// Where the connection is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Stage {
    #[default]
    Off,
    /// The system's store has not given the saved connection yet: it may be
    /// asking the person.
    Opening,
    /// The store refused. There may be a connection, so none is offered anew.
    Locked,
    /// Asking Telegram about the token.
    Checking,
    /// Waiting for the person to send this code to the bot.
    Code {
        bot: String,
        code: String,
        until: SystemTime,
    },
    Connected {
        bot: String,
        computer: String,
        send: bool,
        away_only: bool,
    },
}

/// What is wrong, in a way a person can act on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    TokenShape,
    BadToken,
    Revoked,
    Offline,
    TooMany,
    Blocked,
    Conflict,
    Webhook,
    CodeExpired,
    TooManyTries,
    Vault,
    /// The store takes long to give the saved connection.
    VaultSilent,
    /// The store did not give it.
    VaultRefused,
    Refused,
}

impl Problem {
    pub fn text(self) -> &'static str {
        match self {
            Self::TokenShape => t!(
                "Это не похоже на токен. BotFather присылает его одной строкой: цифры, двоеточие и буквы."
            ),
            Self::BadToken => {
                t!("Telegram не принял токен. Проверь его или получи новый у @BotFather.")
            }
            Self::Revoked => {
                t!("Telegram больше не принимает токен бота. Отключи Telegram и подключи заново.")
            }
            Self::Offline => {
                t!("Нет связи с Telegram. Запросы ждут на компьютере, Boxfish пробует снова.")
            }
            Self::TooMany => t!(
                "Telegram просит подождать: слишком много обращений. Запросы ждут на компьютере."
            ),
            Self::Blocked => t!(
                "Бот не может тебе написать: он заблокирован или чат удалён. Открой бота в Telegram и нажми «Start»."
            ),
            Self::Conflict => t!(
                "Этого бота уже слушает другая программа, например Boxfish на другом компьютере. Telegram отдаёт сообщения бота только одной. Каждому компьютеру нужен свой бот."
            ),
            Self::Webhook => t!(
                "У этого бота включён веб-хук: его сообщения уходят на сайт. Заведи для Boxfish отдельного бота."
            ),
            Self::CodeExpired => t!("Код перестал действовать. Начни заново."),
            Self::TooManyTries => t!("Слишком много неверных кодов. Начни заново."),
            Self::Vault => t!("Не удалось обратиться к защищённому хранилищу системы."),
            Self::VaultSilent => match cfg!(target_os = "macos") {
                true => t!(
                    "Mac ждёт ответа Связки ключей. Ответь в его окне, и Telegram подключится сам."
                ),
                false => t!("Хранилище паролей системы пока не отвечает"),
            },
            Self::VaultRefused => t!(
                "Система не дала Boxfish запись о подключении. Она на месте: открой окно «Telegram» и попробуй снова."
            ),
            Self::Refused => t!("Telegram отказал. Запрос ждёт на компьютере."),
        }
    }
}

/// What waits for the person at the computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    Request(RequestId),
    Question(QuestionId),
}

/// What the phone has to do with something that waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnPhone {
    /// It is sent once the person leaves the computer.
    Later,
    Sent,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Status {
    pub stage: Stage,
    pub problem: Option<Problem>,
    /// The test message reached Telegram since the last command.
    pub tested: bool,
    /// Only what the phone has something to do with.
    pub waiting: BTreeMap<Key, OnPhone>,
}

enum Command {
    Setup { token: String, computer: String },
    Cancel,
    Send(bool),
    AwayOnly(bool),
    Test,
    Disconnect,
    Retry,
}

/// The window's handle. Dropping it ends the connection to Telegram.
pub struct Telegram {
    commands: mpsc::UnboundedSender<Command>,
    status: watch::Receiver<Status>,
    computer: String,
}

/// One thread of its own: a slow network holds up nothing else.
fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("boxfish-telegram")
            .enable_all()
            .build()
            .expect("tokio runtime for Telegram")
    })
}

impl Telegram {
    /// `None` when somebody already holds the broker's phone desk.
    pub fn start(broker: &Broker, config: Config) -> Option<Self> {
        let desk = broker.phone_desk()?;
        let (commands, asked) = mpsc::unbounded_channel();
        let (tell, status) = watch::channel(Status {
            stage: Stage::Opening,
            ..Status::default()
        });
        let computer = config.computer.clone();
        // Subscribed here, so nothing asked from now on is missed.
        let bridge = bridge::Bridge::new(broker, desk, config, tell);
        runtime().spawn(bridge.run(asked));
        Some(Self {
            commands,
            status,
            computer,
        })
    }

    /// The name of this computer as the system calls it, to start with.
    pub fn computer(&self) -> &str {
        &self.computer
    }

    pub fn status(&self) -> watch::Receiver<Status> {
        self.status.clone()
    }

    fn tell(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// Starts connecting: checks the token and gives the code to send.
    pub fn setup(&self, token: String, computer: String) {
        self.tell(Command::Setup { token, computer });
    }

    /// Gives up a connection that is not made yet.
    pub fn cancel(&self) {
        self.tell(Command::Cancel);
    }

    pub fn set_send(&self, on: bool) {
        self.tell(Command::Send(on));
    }

    pub fn set_away_only(&self, on: bool) {
        self.tell(Command::AwayOnly(on));
    }

    pub fn test(&self) {
        self.tell(Command::Test);
    }

    /// Asks the store for the saved connection again, see [`Stage::Locked`].
    pub fn retry(&self) {
        self.tell(Command::Retry);
    }

    /// Forgets the bot, the person and the settings.
    pub fn disconnect(&self) {
        self.tell(Command::Disconnect);
    }
}
