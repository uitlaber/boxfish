//! The words of a message.
//!
//! No markup is used: formatting is given as entities, by position. Whatever
//! came from an agent or a server goes inside a `code` or `pre` entity, where
//! Telegram makes no links, mentions, commands or hashtags out of it.

use boxfish_core::secrets::waits_text;
use boxfish_mcp::{Action, ConnectAsk, ConnectQuestion, Finish, Request};
use jiff::{Timestamp, tz::TimeZone};
use serde_json::{Value, json};
use std::time::SystemTime;

/// The longest message, in characters after the entities are taken apart.
/// Boxfish counts UTF-16 units, which is never less than Telegram counts.
pub(crate) const LIMIT: usize = 4096;
/// Room left under a request for what becomes of it.
const RESERVE: usize = 400;

#[derive(Debug, Clone, Default)]
pub(crate) struct Text {
    pub text: String,
    /// In UTF-16 units, as positions of entities are.
    pub len: usize,
    entities: Vec<(&'static str, usize, usize)>,
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

impl Text {
    pub(crate) fn plain(&mut self, text: &str) -> &mut Self {
        self.text.push_str(text);
        self.len += units(text);
        self
    }

    fn marked(&mut self, kind: &'static str, text: &str) -> &mut Self {
        if !text.is_empty() {
            self.entities.push((kind, self.len, units(text)));
        }
        self.plain(text)
    }

    pub(crate) fn bold(&mut self, text: &str) -> &mut Self {
        self.marked("bold", text)
    }

    /// Words of somebody else.
    pub(crate) fn code(&mut self, text: &str) -> &mut Self {
        self.marked("code", text)
    }

    fn pre(&mut self, text: &str) -> &mut Self {
        self.marked("pre", text)
    }

    fn line(&mut self) -> &mut Self {
        self.plain("\n")
    }

    /// `name: value` on its own line.
    fn field(&mut self, name: &str, value: &str) -> &mut Self {
        self.plain(name).plain(": ").code(value).line()
    }

    pub(crate) fn entities(&self) -> Value {
        self.entities
            .iter()
            .map(|(kind, offset, length)| json!({"type": kind, "offset": offset, "length": length}))
            .collect()
    }
}

pub(crate) fn clock(at: SystemTime) -> String {
    Timestamp::try_from(at)
        .map(|at| {
            at.to_zoned_datetime(TimeZone::system())
                .strftime("%H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

/// A host's name, unless it gives away the address or the user.
fn host_label(name: &str, target: &str) -> String {
    let address = target.rsplit('@').next().unwrap_or_default();
    let address = match address.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => address,
    };
    let address = address.trim_matches(['[', ']']).to_lowercase();
    // A short alias with no dots says nothing about where the server is.
    let real = address.contains('.') || address.contains(':');
    if name.contains('@') || real && name.to_lowercase().contains(&address) {
        return t!("имя скрыто: в нём адрес").into();
    }
    short(&boxfish_mcp::reveal(name).text.replace('\n', " "), 80)
}

fn short(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

/// Cuts to at most `max` UTF-16 units.
fn cut(text: &str, max: usize) -> &str {
    let mut used = 0;
    for (at, c) in text.char_indices() {
        used += c.len_utf16();
        if used > max {
            return &text[..at];
        }
    }
    text
}

fn head(text: &mut Text, title: &str, agent: &str, computer: &str) {
    text.bold(title).line().line();
    match agent.is_empty() {
        true => text.plain(t!("Агент не назвал себя")).line(),
        false => text.field(t!("Агент"), agent),
    };
    text.field(t!("Компьютер"), computer);
}

/// A request without what becomes of it, and whether it can only be rejected
/// from the phone.
pub(crate) fn request(request: &Request, computer: &str) -> (Text, bool) {
    let mut computer_only = boxfish_mcp::PhoneDesk::computer_only(request);
    let mut text = Text::default();
    let title = format!("🤖 {}", request.action.ask_title());
    head(&mut text, &title, &request.agent.claimed_name, computer);
    match request.project.is_empty() {
        true => text.plain(t!("Проект: не указан")).line(),
        false => text.field(t!("Проект"), &request.project),
    };
    match request.role.is_empty() {
        true => text.plain(t!("Роль не указана")).line(),
        false => text.field(t!("Роль"), &request.role),
    };
    text.plain(t!("Имя агента, проект и роль названы самим агентом."))
        .line()
        .line();

    text.plain(t!("Сервер")).plain(": ");
    text.code(&host_label(&request.host_name, &request.host_target));
    if request.production {
        text.plain(" 🔴 ").bold(t!("боевой"));
    }
    text.line();
    match request.reason.trim().is_empty() {
        true => text.plain(t!("Агент не объяснил, зачем это нужно.")).line(),
        false => text.field(t!("Зачем"), &request.reason),
    };
    if let Some(snippet) = &request.snippet {
        let name = boxfish_mcp::reveal(snippet).text.replace('\n', " ");
        text.field(t!("Сниппет"), &short(&name, 80));
    }

    let mut subject = request.shown.text.as_str();
    match (&request.container, request.action) {
        (Some(container), _) => {
            let name = boxfish_mcp::reveal(&container.name).text.replace('\n', " ");
            text.plain(t!("Контейнер")).plain(": ");
            text.code(&short(&name, 80));
            text.plain(", ").plain(&container.state_text()).line();
        }
        (None, Action::ReadTerminal) => {
            text.plain(t!("Весь текст терминала, открытого для этого хоста."))
                .line();
            subject = "";
        }
        (None, Action::RunCommand) => {
            text.plain(t!("Команда:")).line();
        }
        (None, _) => {
            text.plain(t!("Путь:")).line();
        }
    }

    let mut notes = Vec::new();
    if request.shown.hidden {
        notes.push(t!(
            "Здесь есть невидимые символы или переносы строк. Они показаны метками ⟦…⟧."
        ));
    }
    if request.action == Action::WriteFile {
        notes.push(t!("Содержимое файла в Telegram не отправляется."));
    }
    let after: usize = notes.iter().map(|note| units(note) + 1).sum();
    let room = LIMIT.saturating_sub(RESERVE + text.len + after);
    if units(subject) > room {
        computer_only = true;
        let note = t!("Текст не помещается в сообщение целиком.");
        let kept = cut(subject, room.saturating_sub(units(note) + 2));
        text.pre(&format!("{kept}…")).line();
        notes.push(note);
    } else if !subject.is_empty() {
        text.pre(subject).line();
    }
    for note in notes {
        text.plain(note).line();
    }
    (text, computer_only)
}

/// A question of a connection: that there is one, never what it asks.
pub(crate) fn question(question: &ConnectQuestion, computer: &str) -> Text {
    let mut text = Text::default();
    let store = question.ask == ConnectAsk::Store;
    let title = match store {
        true => format!("🔑 {}", waits_text()),
        false => format!("🔑 {}", t!("Нужен ответ на компьютере")),
    };
    head(&mut text, &title, &question.agent.claimed_name, computer);
    text.plain(t!("Сервер")).plain(": ");
    text.code(&host_label(&question.host_name, &question.host_target))
        .line();
    text.plain(match store {
        true if cfg!(target_os = "macos") => t!(
            "Boxfish подключается для агента, и система спрашивает, дать ли ему сохранённый пароль. Ответить можно только на компьютере."
        ),
        // Nobody is asked anything elsewhere.
        true => t!(
            "Boxfish подключается для агента и ждёт сохранённый пароль из хранилища паролей системы."
        ),
        false => t!(
            "Boxfish подключается для агента, и ему нужен твой ответ. Ответить можно только на компьютере."
        ),
    })
    .line();
    text
}

fn state_word(state: &str) -> &'static str {
    match state {
        "running" => t!("работает"),
        "restarting" => t!("перезапускается"),
        "paused" => t!("на паузе"),
        "created" => t!("создан"),
        "exited" => t!("остановлен"),
        "removing" => t!("удаляется"),
        "dead" => t!("не отвечает"),
        _ => t!("неизвестно"),
    }
}

/// How an allowed request ended.
pub(crate) fn finish(action: Action, end: &Finish) -> String {
    let mut line: String = match end {
        Finish::Done => t!("Выполнено").into(),
        Finish::Exit(Some(code)) => t!("Выполнено, код выхода {code}", code = code),
        Finish::Exit(None) => t!("Выполнено, код выхода неизвестен").into(),
        Finish::Signalled => t!("Команда остановлена сигналом").into(),
        Finish::Container(Some(state)) => t!(
            "Выполнено. Контейнер теперь: {state}",
            state = state_word(state)
        ),
        Finish::Container(None) => t!("Выполнено. Состояние контейнера узнать не удалось.").into(),
        Finish::Failed => t!("Ошибка. Подробности в журнале Boxfish.").into(),
        Finish::Refused => t!("Не выполнено. Подробности в журнале Boxfish.").into(),
        Finish::StoreSilent => match cfg!(target_os = "macos") {
            true => t!("⌛ Не выполнено: Связка ключей на Mac не получила ответа вовремя.").into(),
            false => t!("⌛ Не выполнено: хранилище паролей не ответило вовремя.").into(),
        },
        Finish::StoreRefused => match cfg!(target_os = "macos") {
            true => {
                t!("❌ Не выполнено: Связка ключей на Mac отказала в сохранённом пароле.").into()
            }
            false => t!("❌ Не выполнено: система не дала сохранённый пароль.").into(),
        },
        Finish::Stopped => t!("Остановлено кнопкой «Остановить всё»").into(),
        Finish::TakenBack => t!("Прервано кнопкой «Забрать»").into(),
        Finish::Cancelled => t!("Агент отменил запрос, выполнение прервано").into(),
    };
    if action == Action::RunCommand && matches!(end, Finish::Exit(_) | Finish::Signalled) {
        line.push('\n');
        line.push_str(t!("Вывод смотри в журнале Boxfish"));
    }
    line
}
