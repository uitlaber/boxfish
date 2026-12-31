//! The "Агенты" page: who is connected, which hosts they see, what is
//! always allowed and what they did.

use crate::{
    card::{code, dim, text},
    connect::open_connect,
    filter::{self, PERIODS, Period, Span},
    hub::{Agents, AgentsEvent},
    passes::PassList,
    telegram::open_telegram,
};
use boxfish_core::model::{AgentAccess, Environment, Host};
use boxfish_core::text::io_text;
use boxfish_mcp::{
    Action, JournalEntry, Outcome, PASS_ENDED, PASS_GIVEN, REPLIES_SAVED, Record, Rule,
};
use boxfish_telegram::Stage;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        dialog::DialogButtonProps,
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        scroll::ScrollableElement as _,
        tab::{Tab, TabBar},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use jiff::{Timestamp, ZonedDateTime, tz::TimeZone};
use std::{cell::Cell, rc::Rc, sync::Arc};

pub struct AgentsPage {
    agents: Entity<Agents>,
    /// The line of the journal shown in full.
    open: Option<JournalEntry>,
    /// What the open line did, when it had to be read from disk.
    record: Option<Arc<Record>>,
    reading: Option<Task<()>>,
    /// Hosts of the journal, by name, and the one the person picked.
    hosts: Vec<(String, SharedString)>,
    host: Option<String>,
    search: Entity<InputState>,
    period: Period,
    from: Entity<InputState>,
    to: Entity<InputState>,
    /// The lines that fit the search, no more than `limit` of them.
    lines: Vec<JournalEntry>,
    fitting: usize,
    limit: usize,
    pub(crate) passes: Entity<PassList>,
    scroll: ScrollHandle,
    /// Bring the open line into view once it is drawn.
    bring: Rc<Cell<bool>>,
    _subscriptions: Vec<Subscription>,
}

/// Journal lines shown at once, and added by «Показать ещё».
const PAGE: usize = 100;

/// `12:31` today, `03.05 12:31` on another day.
fn clock(ms: u64, now: Timestamp, zone: &TimeZone) -> String {
    let Ok(stamp) = Timestamp::from_millisecond(ms as i64) else {
        return String::new();
    };
    let at = stamp.to_zoned_datetime(zone.clone());
    let pattern = match at.date() == now.to_zoned_datetime(zone.clone()).date() {
        true => "%H:%M",
        false => t!("%d.%m %H:%M"),
    };
    at.strftime(pattern).to_string()
}

pub(crate) fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// What happened, and whether it reads as a failure.
pub(crate) fn status(entry: &JournalEntry) -> (String, bool) {
    let detail = entry.detail.trim();
    match entry.outcome {
        Outcome::Done if detail.is_empty() => (t!("Выполнено").into(), false),
        Outcome::Done => (capitalized(detail), false),
        Outcome::Denied if entry.phone => (t!("Отклонено с телефона").into(), false),
        Outcome::Denied => (t!("Отклонено тобой").into(), false),
        Outcome::Expired => (t!("Не дождался ответа").into(), false),
        Outcome::Cancelled if detail.is_empty() => (t!("Отменено агентом").into(), false),
        Outcome::Cancelled => (capitalized(detail), false),
        Outcome::Stopped => (t!("Остановлено тобой").into(), false),
        Outcome::Failed if detail.is_empty() => (t!("Ошибка").into(), true),
        Outcome::Failed => (t!("Ошибка: {detail}", detail = detail), true),
        Outcome::Refused if detail.is_empty() => (t!("Отказано").into(), true),
        Outcome::Refused => (t!("Отказано: {detail}", detail = detail), true),
    }
}

/// The same line, whether or not its record is at hand.
fn same(one: &JournalEntry, other: &JournalEntry) -> bool {
    (one.time_ms, one.agent_id, &one.reply, &one.subject)
        == (other.time_ms, other.agent_id, &other.reply, &other.subject)
}

/// The tool of a journal line, for lines that have no command or path.
fn tool(name: &str) -> &'static str {
    match name {
        "run_command" => t!("Команда"),
        "run_snippet" => t!("Сниппет"),
        "list_dir" => t!("Папка"),
        "read_file" => t!("Чтение файла"),
        "write_file" => t!("Запись файла"),
        "read_terminal" => t!("Чтение терминала"),
        "list_hosts" => t!("Список хостов"),
        "list_snippets" => t!("Список сниппетов"),
        "server_info" => t!("Сведения о сервере"),
        "docker_list" => t!("Список контейнеров"),
        "docker_logs" => t!("Логи контейнера"),
        "docker_action" => t!("Управление контейнером"),
        PASS_GIVEN | PASS_ENDED => t!("Временное разрешение"),
        _ => t!("Запрос"),
    }
}

/// The line is about a temporary permission itself, not about a call.
fn about_pass(entry: &JournalEntry) -> bool {
    [PASS_GIVEN, PASS_ENDED].contains(&entry.action.as_str())
}

impl AgentsPage {
    pub fn new(agents: Entity<Agents>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = vec![cx.observe(&agents, |this, _, cx| this.look_up(cx))];
        let [search, from, to] = Self::hints().map(|hint| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
            subscriptions.push(cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.limit = PAGE;
                    this.look_up(cx);
                }
            }));
            input
        });
        let mut this = Self {
            scroll: ScrollHandle::new(),
            bring: Rc::default(),
            passes: cx.new(|cx| PassList::new(agents.clone(), cx)),
            agents,
            open: None,
            record: None,
            reading: None,
            hosts: Vec::new(),
            host: None,
            search,
            period: Period::All,
            from,
            to,
            lines: Vec::new(),
            fitting: 0,
            limit: PAGE,
            _subscriptions: subscriptions,
        };
        this.look_up(cx);
        this
    }

    fn hints() -> [&'static str; 3] {
        [t!("Найти в журнале"), t!("25.12 09:00"), t!("25.12 18:30")]
    }

    /// Texts the fields keep, in the language of now.
    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for (input, hint) in [&self.search, &self.from, &self.to]
            .into_iter()
            .zip(Self::hints())
        {
            input.update(cx, |input, cx| input.set_placeholder(hint, window, cx));
        }
        // The names of the lines are words too.
        self.look_up(cx);
        cx.notify();
    }

    /// The typed end of the period; `Err` when it cannot be read.
    fn typed(&self, end: bool, now: &ZonedDateTime, cx: &App) -> Result<Option<i64>, ()> {
        let input = if end { &self.to } else { &self.from };
        let text = input.read(cx).value();
        match text.trim() {
            "" => Ok(None),
            text => filter::moment(text, end, now).map(Some).ok_or(()),
        }
    }

    /// Picks the lines to show. Not done while drawing: outputs are long.
    fn look_up(&mut self, cx: &mut Context<Self>) {
        let now = ZonedDateTime::now();
        let span = match self.period {
            Period::Range => Span {
                from: self.typed(false, &now, cx).unwrap_or_default(),
                to: self.typed(true, &now, cx).unwrap_or_default(),
            },
            period => Span {
                from: filter::since(period, &now),
                to: None,
            },
        };
        let query = self.search.read(cx).value().trim().to_lowercase();
        self.lines.clear();
        self.fitting = 0;
        self.hosts.clear();
        for entry in self.agents.read(cx).journal() {
            // The newest line has the name the host has now.
            if !entry.host_id.is_empty() && !self.hosts.iter().any(|(id, _)| *id == entry.host_id) {
                let host = (entry.host_id.clone(), entry.host.clone().into());
                self.hosts.push(host);
            }
        }
        self.hosts
            .sort_by_cached_key(|(_, name)| name.to_lowercase());
        if !self
            .hosts
            .iter()
            .any(|(id, _)| Some(id) == self.host.as_ref())
        {
            self.host = None;
        }
        for entry in self.agents.read(cx).journal() {
            let fits = span.holds(entry.time_ms)
                && self.host.as_ref().is_none_or(|id| *id == entry.host_id)
                && (query.is_empty() || {
                    let about = format!("{}\n{}", tool(&entry.action), status(entry).0);
                    filter::matches(entry, &about, &query)
                });
            if fits {
                self.fitting += 1;
                if self.lines.len() < self.limit {
                    self.lines.push(entry.clone());
                }
            }
        }
        cx.notify();
    }

    /// Shows only what was done on this host; `None` is all of them.
    pub(crate) fn pick_host(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.host = id;
        self.limit = PAGE;
        self.look_up(cx);
    }

    fn host_menu(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let all = SharedString::from(t!("Все хосты"));
        let mut choices = vec![(None, all.clone())];
        choices.extend(
            self.hosts
                .iter()
                .map(|(id, name)| (Some(id.clone()), name.clone())),
        );
        let picked = self.host.clone();
        let label = choices
            .iter()
            .find(|(id, _)| *id == picked)
            .map_or(all, |(_, name)| name.clone());
        let this = cx.weak_entity();
        Button::new("journal-host")
            .icon(IconName::Server)
            .label(label.clone())
            .accessibility_label(label)
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                choices
                    .iter()
                    .fold(menu.max_h(px(320.)).scrollable(true), |menu, (id, name)| {
                        let (this, id) = (this.clone(), id.clone());
                        menu.item(
                            PopupMenuItem::new(name.clone())
                                .checked(id == picked)
                                .on_click(move |_, _, cx| {
                                    let id = id.clone();
                                    let _ = this.update(cx, |this, cx| this.pick_host(id, cx));
                                }),
                        )
                    })
            })
    }

    /// Opens a line, or closes it when it is open.
    fn toggle(&mut self, entry: &JournalEntry, cx: &mut Context<Self>) {
        self.record = None;
        self.reading = None;
        if self.open.as_ref().is_some_and(|open| same(open, entry)) {
            self.open = None;
        } else {
            self.open = Some(entry.clone());
            if entry.record.is_none() && !entry.reply.is_empty() {
                let broker = self.agents.read(cx).broker().clone();
                let entry = entry.clone();
                let read = cx
                    .background_executor()
                    .spawn(async move { broker.record(&entry) });
                self.reading = Some(cx.spawn(async move |this, cx| {
                    let record = read.await;
                    let _ = this.update(cx, |this, cx| {
                        this.record = record;
                        this.reading = None;
                        cx.notify();
                    });
                }));
            }
        }
        cx.notify();
    }

    /// Opens this line and brings it into view, whatever was looked for in the
    /// journal before.
    pub fn show_line(&mut self, entry: &JournalEntry, window: &mut Window, cx: &mut Context<Self>) {
        let found = self
            .agents
            .read(cx)
            .journal()
            .enumerate()
            .find(|(_, line)| same(line, entry))
            .map(|(at, line)| (at, line.clone()));
        // The journal may have been cleared since.
        let Some((at, line)) = found else {
            return;
        };
        self.search
            .update(cx, |search, cx| search.set_value("", window, cx));
        self.host = None;
        self.period = Period::All;
        self.limit = (at + 1).next_multiple_of(PAGE);
        self.look_up(cx);
        if !self.open.as_ref().is_some_and(|open| same(open, &line)) {
            self.toggle(&line, cx);
        }
        self.bring.set(true);
        cx.notify();
    }

    fn ask_clear(&self, window: &mut Window, cx: &mut Context<Self>) {
        let broker = self.agents.read(cx).broker().clone();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let broker = broker.clone();
            dialog
                .title(t!("Очистить журнал?"))
                .description(t!(
                    "Все записи и сохранённые ответы удалятся. Вернуть их нельзя."
                ))
                .button_props(
                    DialogButtonProps::default()
                        .show_cancel(true)
                        .cancel_text(t!("Отмена"))
                        .ok_text(t!("Очистить"))
                        .ok_variant(ButtonVariant::Danger),
                )
                .on_ok(move |_, window, cx| {
                    if let Err(error) = broker.clear_journal() {
                        let text = t!("Не удалось очистить журнал: {}", io_text(&error));
                        window.push_notification(Notification::error(text), cx);
                    }
                    true
                })
        });
    }

    fn journal_filter(&self, cx: &Context<Self>) -> impl IntoElement {
        let at = PERIODS
            .iter()
            .position(|(period, _)| *period == self.period);
        let now = ZonedDateTime::now();
        let end = |input: &Entity<InputState>, id: &'static str, name: &'static str| {
            h_flex().gap_2().child(dim(name, cx).flex_none()).child(
                div()
                    .w(px(160.))
                    .child(Input::new(input).id(id).aria_label(name)),
            )
        };
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div().flex_1().min_w(px(200.)).child(
                            Input::new(&self.search)
                                .id("journal-search")
                                .aria_label(t!("Найти в журнале"))
                                .prefix(Icon::new(IconName::Search).size(px(15.)))
                                .cleanable(true),
                        ),
                    )
                    .child(self.host_menu(cx))
                    .child(
                        TabBar::new("journal-period")
                            .segmented()
                            .selected_index(at.unwrap_or(0))
                            .children(
                                PERIODS
                                    .iter()
                                    .map(|(_, name)| Tab::new().label(boxfish_lang::get(name))),
                            )
                            .on_click(cx.listener(|this, at: &usize, _, cx| {
                                this.period = PERIODS[*at].0;
                                this.limit = PAGE;
                                this.look_up(cx);
                            })),
                    ),
            )
            .when(self.period == Period::Range, |this| {
                let wrong =
                    self.typed(false, &now, cx).is_err() || self.typed(true, &now, cx).is_err();
                this.child(
                    h_flex()
                        .flex_wrap()
                        .gap_3()
                        .child(end(&self.from, "journal-from", t!("С")))
                        .child(end(&self.to, "journal-to", t!("По")))
                        .child(match wrong {
                            true => text(
                                "journal-wrong",
                                t!("Пиши так: 25.12 09:00, 25.12 или 09:00"),
                            )
                            .text_size(px(13.))
                            .text_color(cx.theme().danger),
                            false => {
                                dim(t!("Можно только дату или только время"), cx).text_size(px(13.))
                            }
                        }),
                )
            })
    }

    fn section(title: &'static str, cx: &App) -> Div {
        v_flex().gap_2().child(
            div()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().muted_foreground)
                .child(title),
        )
    }

    fn note(id: &'static str, message: &'static str, cx: &App) -> Div {
        text(id, message).text_color(cx.theme().muted_foreground)
    }

    fn header(&self, stopped: bool, cx: &Context<Self>) -> impl IntoElement {
        let switch = match stopped {
            true => Button::new("agents-resume")
                .icon(IconName::Play)
                .label(t!("Возобновить"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.agents.update(cx, |agents, cx| agents.resume(cx));
                })),
            false => Button::new("agents-stop")
                .icon(IconName::Square)
                .label(t!("Остановить всё"))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.agents.update(cx, |agents, cx| agents.stop_all(cx));
                })),
        };
        h_flex()
            .flex_wrap()
            .gap_2()
            .child(
                div()
                    .flex_1()
                    .min_w(px(120.))
                    .text_size(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t!("Агенты")),
            )
            .child(switch)
            .when(self.agents.read(cx).telegram().is_some(), |row| {
                row.child(
                    Button::new("agents-telegram")
                        .label("Telegram")
                        .on_click(cx.listener(|this, _, window, cx| {
                            open_telegram(this.agents.clone(), window, cx);
                        })),
                )
            })
            .child(
                Button::new("agents-connect")
                    .primary()
                    .icon(IconName::Plus)
                    .label(t!("Подключить"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        let lines = this.agents.read(cx).setup_lines();
                        open_connect(lines, window, cx);
                    })),
            )
    }

    fn banner(id: &'static str, message: SharedString, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .items_start()
            .gap_3()
            .px_4()
            .py_3()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.danger)
            .child(
                Icon::new(IconName::TriangleAlert)
                    .size(px(16.))
                    .mt(px(2.))
                    .flex_none()
                    .text_color(theme.danger),
            )
            .child(text(id, message).flex_1())
    }

    fn chip(name: &str, state: String, online: bool, at: usize, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        let name: SharedString = match name.trim().is_empty() {
            true => t!("Без имени").into(),
            false => name.to_string().into(),
        };
        let prefix = if online { "agent-on" } else { "agent-off" };
        h_flex()
            .id(SharedString::from(format!("{prefix}-{at}")))
            .role(Role::Label)
            .test_support()
            .aria_label(SharedString::from(format!("{name}: {state}")))
            .max_w_full()
            .h(px(30.))
            .px(px(11.))
            .gap(px(7.))
            .rounded_full()
            .border_1()
            .border_color(theme.border)
            .child(div().flex_none().size(px(8.)).rounded_full().bg(if online {
                theme.success
            } else {
                theme.muted_foreground
            }))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(13.))
                    .text_color(theme.muted_foreground)
                    .child(state),
            )
    }

    fn host_button(&self, host: &Host, open: bool, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mode = match host.agent_access() {
            _ if open => t!("без вопросов"),
            AgentAccess::Allow => t!("сразу"),
            _ => t!("спрашивает"),
        };
        let production = host.environment == Environment::Production;
        let id = host.id.clone();
        h_flex()
            .id(SharedString::from(format!("agent-host-{}", host.id)))
            .role(Role::Button)
            .test_support()
            .aria_label(SharedString::from(format!("{}: {mode}", host.name)))
            .max_w_full()
            .h(px(32.))
            .px(px(10.))
            .gap(px(8.))
            .rounded(theme.radius)
            .border_1()
            .border_color(if open { theme.danger } else { theme.border })
            .hover(|this| this.bg(theme.list_hover))
            .child(Icon::new(IconName::Server).size(px(15.)).flex_none())
            .child(div().min_w_0().truncate().child(host.name.clone()))
            .child(
                div()
                    .flex_none()
                    .text_size(px(13.))
                    .text_color(match open {
                        true => theme.danger,
                        false => theme.muted_foreground,
                    })
                    .child(mode),
            )
            .when(production, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(theme.danger)
                        .child(t!("боевой")),
                )
            })
            .on_click(cx.listener(move |_, _, _, cx| {
                let id = id.clone();
                cx.emit(AgentsEvent::OpenHost(id));
            }))
    }

    fn rule_row(&self, rule: &Rule, host: String, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let what = match rule.action {
            Action::RunCommand => None,
            action => Some(action.title()),
        };
        let subject = boxfish_mcp::reveal(&rule.subject).text.replace('\n', " ");
        // The rule of a log is a name, not a command: say what it is for.
        let label = match rule.action {
            Action::DockerLogs => {
                t!(
                    "{host}: логи контейнера {name}",
                    host = host,
                    name = subject
                )
            }
            _ => format!("{host}: {subject}"),
        };
        let id = rule.id.clone();
        h_flex()
            .id(SharedString::from(format!("rule-{}", rule.id)))
            .role(Role::Label)
            .test_support()
            .aria_label(SharedString::from(label.clone()))
            .h(px(36.))
            .gap_3()
            .border_b_1()
            .border_color(theme.border)
            .child(div().flex_none().max_w(px(160.)).truncate().child(host))
            .children(what.map(|what| dim(what, cx).flex_none().text_size(px(13.))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(theme.mono_font_family.clone())
                    .text_size(px(13.))
                    .child(subject),
            )
            .child(
                Button::new(SharedString::from(format!("rule-revoke-{}", rule.id)))
                    .ghost()
                    .small()
                    .icon(IconName::X)
                    .tooltip(t!("Отозвать разрешение: {label}", label = label))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.agents.update(cx, |agents, cx| agents.revoke(&id, cx));
                    })),
            )
    }

    /// The whole command and what came back, under its line.
    fn journal_record(&self, entry: &JournalEntry, cx: &App) -> impl IntoElement {
        let record = entry.record.as_ref().or(self.record.as_ref());
        let subject = match record {
            Some(record) => record.subject.clone(),
            None => entry.subject.clone(),
        };
        let title = |title: String| dim(title, cx).flex_1().text_size(px(13.));
        let copy = |id: String, name: &str, text: String| {
            let label = SharedString::from(t!("Скопировать: {name}", name = name));
            Button::new(SharedString::from(id))
                .ghost()
                .small()
                .icon(IconName::Copy)
                .tooltip(label.clone())
                .accessibility_label(label)
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
                })
        };
        // Which line is open: another one starts its boxes from the top.
        let of = (entry.time_ms, entry.agent_id, &entry.reply, &entry.subject);
        let block = |id: &'static str, name: String, shown: String, height: f32| {
            let empty = shown.is_empty();
            v_flex()
                .gap_1()
                .child(h_flex().child(title(name.clone())).when(!empty, |row| {
                    row.child(copy(format!("{id}-copy"), &name, shown.clone()))
                }))
                .child(code(
                    id,
                    of,
                    match empty {
                        true => t!("(пусто)").into(),
                        false => shown.into(),
                    },
                    height,
                    cx,
                ))
        };
        const PARTS: [&str; 2] = ["journal-reply", "journal-reply-2"];
        v_flex()
            .id("journal-record")
            .py_3()
            .gap_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .when(!subject.is_empty(), |this| {
                this.child(block(
                    "journal-command",
                    tool(&entry.action).into(),
                    subject,
                    160.,
                ))
            })
            .when(
                !entry.role.is_empty() || !entry.project.is_empty(),
                |this| {
                    let who = crate::card::claims(&entry.role, &entry.project);
                    this.child(text("journal-who", who).text_size(px(13.)))
                },
            )
            .map(|this| match record {
                Some(record) => this
                    .when(!record.reason.is_empty(), |this| {
                        let reason = t!("Агент объяснил: {}", record.reason);
                        this.child(text("journal-reason", reason).text_size(px(13.)))
                    })
                    .children(
                        PARTS.iter().zip(&record.parts).map(|(id, (name, shown))| {
                            block(id, name.clone(), shown.clone(), 340.)
                        }),
                    ),
                // Nothing ran and nothing came back.
                None if about_pass(entry) => this,
                None => {
                    let why = if self.reading.is_some() {
                        t!("Читаю ответ…")
                    } else if entry.host.is_empty() {
                        t!("Boxfish отказал сразу: на сервер ничего не ушло.")
                    } else if !entry.reply.is_empty() && cfg!(target_os = "macos") {
                        t!(
                            "Ответ не читается: он уже удалён (Boxfish хранит ответы 30 дней) или \
                         Связка ключей не дала ключ."
                        )
                    } else if !entry.reply.is_empty() {
                        t!("Ответ уже удалён: Boxfish хранит ответы 30 дней.")
                    } else if REPLIES_SAVED {
                        t!("Ответа нет: когда агент это делал, Boxfish не записывал ответы.")
                    } else {
                        t!("Ответа нет: здесь Boxfish помнит ответы, только пока открыт.")
                    };
                    this.child(Self::note("journal-no-record", why, cx).text_size(px(13.)))
                }
            })
    }

    /// Lies over the open line and brings it into view when it is wanted.
    fn brought(&self) -> impl IntoElement + use<> {
        let (bring, scroll) = (self.bring.clone(), self.scroll.clone());
        canvas(
            move |line, window, cx| {
                if !bring.replace(false) {
                    return;
                }
                // The page may be drawn for the first time: its own place is
                // known only after this frame.
                window.defer(cx, move |window, _| {
                    let view = scroll.bounds();
                    let below = (line.bottom() - view.bottom()).max(px(0.));
                    // The top of a line higher than the page matters more.
                    let by = (-below).max(view.top() - line.top());
                    let offset = scroll.offset();
                    scroll.set_offset(point(offset.x, offset.y + by));
                    window.refresh();
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    fn journal_row(
        &self,
        entry: &JournalEntry,
        at: usize,
        (narrow, wide, dated): (bool, bool, bool),
        now: Timestamp,
        zone: &TimeZone,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let theme = cx.theme();
        let open = self.open.as_ref().is_some_and(|open| same(open, entry));
        let this_entry = entry.clone();
        let (state, failed) = status(entry);
        let by_pass = entry.pass && !about_pass(entry);
        let host = match entry.host.is_empty() {
            true => "—".to_string(),
            false => entry.host.clone(),
        };
        let subject = entry.subject.replace('\n', " ");
        let label = format!("{host} | {} | {subject} | {state}", tool(&entry.action));
        let row = h_flex()
            .id(SharedString::from(format!("journal-{at}")))
            .role(Role::Button)
            .test_support()
            .aria_label(SharedString::from(label))
            .cursor_pointer()
            .hover(|row| row.bg(theme.list_hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.toggle(&this_entry, cx);
            }))
            .h(px(32.))
            .gap_3()
            .text_size(px(13.))
            .border_b_1()
            .border_color(theme.border)
            .child(
                Icon::new(match open {
                    true => IconName::ChevronDown,
                    false => IconName::ChevronRight,
                })
                .size(px(14.))
                .flex_none()
                .text_color(theme.muted_foreground),
            )
            .child(
                dim(clock(entry.time_ms, now, zone), cx)
                    .flex_none()
                    .w(px(if dated { 78. } else { 36. }))
                    .whitespace_nowrap(),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(match (narrow, wide) {
                        (true, _) => 84.,
                        (_, true) => 220.,
                        _ => 130.,
                    }))
                    .truncate()
                    .child(host),
            )
            .child(match subject.is_empty() {
                true => dim(tool(&entry.action), cx).flex_1().truncate(),
                false if about_pass(entry) => dim(subject, cx).flex_1().truncate(),
                false => div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(theme.mono_font_family.clone())
                    .child(subject),
            })
            .when(!narrow, |row| {
                row.child(
                    dim(entry.agent.clone(), cx)
                        .flex_none()
                        .w(px(120.))
                        .truncate(),
                )
            })
            // The mark stands in the room of the state, so that the columns
            // do not move. Without the agent's column there is none to move.
            .child(
                h_flex()
                    .flex_none()
                    .w(px(if narrow && !by_pass { 130. } else { 220. }))
                    .justify_end()
                    .gap(px(6.))
                    .when(by_pass, |state| {
                        state.child(
                            Icon::new(IconName::Timer)
                                .size(px(14.))
                                .flex_none()
                                .text_color(theme.danger),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("journal-state-{at}")))
                            .min_w_0()
                            .truncate()
                            .text_color(if failed {
                                theme.danger
                            } else {
                                theme.muted_foreground
                            })
                            .tooltip({
                                let state = state.clone();
                                move |window, cx| {
                                    component::tooltip::Tooltip::new(state.clone())
                                        .build(window, cx)
                                }
                            })
                            .child(state),
                    ),
            );
        v_flex().relative().child(row).when(open, |this| {
            this.child(self.journal_record(entry, cx))
                .child(self.brought())
        })
    }
}

impl EventEmitter<AgentsEvent> for AgentsPage {}

impl Render for AgentsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let agents = self.agents.read(cx);
        let narrow = window.viewport_size().width <= px(800.);
        let wide = window.viewport_size().width >= px(1500.);
        let zone = TimeZone::system();
        let now = Timestamp::now();
        let stopped = agents.is_stopped();

        let mut chips: Vec<AnyElement> = Vec::new();
        for (at, agent) in agents.agents().iter().enumerate() {
            let chip = Self::chip(&agent.claimed_name, t!("работает").into(), true, at, cx);
            chips.push(chip.into_any_element());
        }
        for (at, (agent, left)) in agents.gone().iter().enumerate() {
            let state = t!("был в {}", clock(*left, now, &zone));
            chips.push(Self::chip(&agent.claimed_name, state, false, at, cx).into_any_element());
        }

        let hosts = agents.visible_hosts();
        let passes = agents.passes();
        let open = |host: &Host| passes.iter().any(|pass| pass.host_id == host.id);
        let rules: Vec<(Rule, String)> = agents
            .rules()
            .iter()
            .map(|rule| {
                let host = agents.host_name(&rule.host_id);
                (
                    rule.clone(),
                    host.unwrap_or_else(|| t!("Удалённый хост").into()),
                )
            })
            .collect();
        let any = agents.journal().next().is_some();
        let all = agents.journal().count();
        // One width of the time for all lines, so that the columns stand still.
        let dated = self
            .lines
            .iter()
            .any(|entry| clock(entry.time_ms, now, &zone).len() > 5);
        let journal: Vec<AnyElement> = self
            .lines
            .iter()
            .enumerate()
            .map(|(at, entry)| {
                self.journal_row(entry, at, (narrow, wide, dated), now, &zone, cx)
                    .into_any_element()
            })
            .collect();
        let problem = agents.problem().cloned();
        let telegram = agents.telegram_status();
        let telegram = telegram
            .problem
            .filter(|_| {
                matches!(
                    telegram.stage,
                    Stage::Connected { .. } | Stage::Opening | Stage::Locked
                )
            })
            .map(|problem| format!("Telegram: {}", problem.text()).into());

        let column = v_flex()
            .w_full()
            .p(px(if narrow { 16. } else { 24. }))
            .gap(px(22.))
            .child(self.header(stopped, cx))
            .children(problem.map(|problem| Self::banner("agents-problem", problem, cx)))
            .children(telegram.map(|problem| Self::banner("agents-telegram-problem", problem, cx)))
            .when(stopped, |column| {
                column.child(Self::banner(
                    "agents-stopped",
                    t!(
                        "Агенты остановлены. Они не могут ничего выполнить, пока ты не возобновишь \
                     доступ."
                    )
                    .into(),
                    cx,
                ))
            })
            .when(!passes.is_empty(), |column| {
                column.child(self.passes.clone())
            })
            .child(match chips.is_empty() {
                true => Self::note(
                    "agents-nobody",
                    t!(
                        "Пока никто не подключён. Нажми «Подключить», чтобы получить команду для \
                     своего агента."
                    ),
                    cx,
                )
                .into_any_element(),
                false => h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(chips)
                    .into_any_element(),
            })
            .child(
                Self::section(t!("Доступные хосты"), cx).child(match hosts.is_empty() {
                    true => Self::note(
                        "agents-no-hosts",
                        t!("Ни одного. Доступ включается в настройках хоста."),
                        cx,
                    )
                    .into_any_element(),
                    false => h_flex()
                        .flex_wrap()
                        .gap_2()
                        .children(
                            hosts
                                .iter()
                                .map(|host| self.host_button(host, open(host), cx)),
                        )
                        .into_any_element(),
                }),
            )
            .child(
                Self::section(t!("Разрешено всегда"), cx).child(match rules.is_empty() {
                    true => Self::note(
                        "agents-no-rules",
                        t!("Ничего. Сюда попадает то, что ты разрешил кнопкой «Разрешать всегда»."),
                        cx,
                    )
                    .into_any_element(),
                    false => {
                        v_flex()
                            .children(rules.into_iter().map(|(rule, host)| {
                                self.rule_row(&rule, host, cx).into_any_element()
                            }))
                            .into_any_element()
                    }
                }),
            )
            .child(
                Self::section(t!("Журнал"), cx)
                    .relative()
                    .when(any, |this| {
                        this.child(
                            div().absolute().top(px(-6.)).right_0().child(
                                Button::new("journal-clear")
                                    .ghost()
                                    .small()
                                    .icon(IconName::Trash)
                                    .label(t!("Очистить"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.ask_clear(window, cx)
                                    })),
                            ),
                        )
                    })
                    .when(any, |this| this.child(self.journal_filter(cx)))
                    .when(self.fitting < all, |this| {
                        let found = t!("Найдено: {} из {}", self.fitting, all);
                        this.child(
                            text("journal-found", found)
                                .text_size(px(13.))
                                .text_color(cx.theme().muted_foreground),
                        )
                    })
                    .child(match any {
                        false => {
                            Self::note("agents-no-journal", t!("Агенты пока ничего не делали."), cx)
                                .into_any_element()
                        }
                        true => v_flex().children(journal).into_any_element(),
                    })
                    .when(self.lines.len() < self.fitting, |this| {
                        this.child(
                            h_flex().child(
                                Button::new("journal-more")
                                    .label(t!("Показать ещё"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.limit += PAGE;
                                        this.look_up(cx);
                                    })),
                            ),
                        )
                    }),
            );
        div()
            .id("agents-page")
            .test_support()
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                div()
                    .id("agents-scroll")
                    .size_full()
                    .track_scroll(&self.scroll)
                    .overflow_y_scroll()
                    .child(column),
            )
            .vertical_scrollbar(&self.scroll)
    }
}
