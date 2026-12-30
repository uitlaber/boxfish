//! The card in the corner: what an agent asks to do, and the questions of a
//! connection Boxfish opens for an agent.
//!
//! It never takes the focus, so keys typed into a terminal cannot answer it,
//! and it keeps the oldest request under the buttons: a new one only joins
//! the queue. Only the notice about the store of secrets lets others pass. When the content does change, the buttons rest for [`GUARD`].
//!
//! A request to a production host has a second step: a temporary permission
//! for everything. It starts anew each time, with no term chosen.

use crate::{
    flash,
    hub::{Agents, AgentsEvent, Waiting},
    passes::{moment, strips_height},
};
use boxfish_core::{
    secrets::{waits_for_agent_text, waits_text},
    ssh::{Container, ContainerState, HostKeyKind, SecretKind, SecretText},
};
use boxfish_mcp::{
    Action, AgentInfo, ConnectAnswer, ConnectAsk, ConnectQuestion, DecisionError, PASS_TERMS,
    QuestionId, Request, RequestId, reveal, term_text,
};
use boxfish_telegram::{self as bot, OnPhone};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Selectable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use jiff::tz::TimeZone;
use std::{
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};

/// After the card's content changes, its buttons ignore clicks this long: a
/// click aimed at what was there a moment ago must not answer something else.
pub const GUARD: Duration = Duration::from_millis(700);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Request(RequestId),
    Question(QuestionId),
}

fn key_of(waiting: &Waiting) -> Key {
    match waiting {
        Waiting::Request(request) => Key::Request(request.id),
        Waiting::Question(question) => Key::Question(question.id),
    }
}

#[derive(Clone, Copy)]
enum Decision {
    Approve,
    Deny,
    Always,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Choice {
    Quarter,
    Hour,
    Own,
}

/// Why there is no term yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoTerm {
    NotChosen,
    Empty,
    NotNumber,
    TooShort,
    TooLong,
}

impl NoTerm {
    fn text(self) -> &'static str {
        match self {
            NoTerm::NotChosen => t!("Выбери срок"),
            NoTerm::Empty => t!("Впиши число: от 1 минуты до 24 часов"),
            NoTerm::NotNumber => t!("Нужно целое число, например 45"),
            NoTerm::TooShort => t!("Не меньше 1 минуты"),
            NoTerm::TooLong => t!("Не больше 24 часов"),
        }
    }
}

/// A term as the person typed it.
fn typed_term(text: &str, hours: bool) -> Result<Duration, NoTerm> {
    let text = text.trim();
    if text.is_empty() {
        return Err(NoTerm::Empty);
    }
    if !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(NoTerm::NotNumber);
    }
    // Only digits: what does not fit is too long.
    let count: u64 = text.parse().unwrap_or(u64::MAX);
    let unit = if hours { 60 * 60 } else { 60 };
    let term = Duration::from_secs(count.saturating_mul(unit));
    match term {
        term if term < PASS_TERMS.0 => Err(NoTerm::TooShort),
        term if term > PASS_TERMS.1 => Err(NoTerm::TooLong),
        term => Ok(term),
    }
}

/// The second step of a request to a production host.
struct Lending {
    choice: Option<Choice>,
    amount: Entity<InputState>,
    /// What the number means: hours or minutes.
    hours: bool,
    /// Where the keyboard was before the number took it.
    before: Option<FocusHandle>,
    _watch: Subscription,
    /// Keeps "until" true.
    _clock: Task<()>,
}

impl Lending {
    fn term(&self, cx: &App) -> Result<Duration, NoTerm> {
        match self.choice {
            None => Err(NoTerm::NotChosen),
            Some(Choice::Quarter) => Ok(Duration::from_secs(15 * 60)),
            Some(Choice::Hour) => Ok(Duration::from_secs(60 * 60)),
            Some(Choice::Own) => typed_term(&self.amount.read(cx).value(), self.hours),
        }
    }
}

type Attention = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct RequestCard {
    agents: Entity<Agents>,
    shown: Option<Key>,
    armed: bool,
    error: Option<SharedString>,
    /// Answers to the question on the card.
    inputs: Vec<Entity<InputState>>,
    /// Open while the person decides about a temporary permission.
    lending: Option<Lending>,
    attention: Attention,
    notify: bool,
    /// Since when a notification of the system is out.
    announced: Option<Instant>,
    arming: Option<Task<()>>,
    input_watch: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

/// One notification for all requests: a new one takes its place.
const NOTIFICATION: &str = "agent-request";

impl RequestCard {
    pub fn new(agents: Entity<Agents>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe_in(&agents, window, |this, _, window, cx| this.sync(window, cx)),
            cx.subscribe_in(
                &agents,
                window,
                |this, _, event: &AgentsEvent, window, cx| {
                    if *event == AgentsEvent::Asked && !window.is_window_active() {
                        let attention = this.attention.clone();
                        attention(window, cx);
                        this.announce(cx);
                    }
                },
            ),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.withdraw(cx);
                }
            }),
        ];
        let handle = window.window_handle();
        cx.on_system_notification_response(move |response, cx| {
            if response.tag == NOTIFICATION {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
        });
        let mut this = Self {
            agents,
            shown: None,
            armed: false,
            error: None,
            inputs: Vec::new(),
            lending: None,
            attention: Rc::new(|window, _| flash::flash(window)),
            notify: true,
            announced: None,
            arming: None,
            input_watch: Vec::new(),
            _subscriptions: subscriptions,
        };
        this.sync(window, cx);
        this
    }

    /// What to do when something is asked while the window is not active.
    /// By default the taskbar button blinks. The hook gets no request on
    /// purpose: a command must not appear in a system notification.
    pub fn on_attention(&mut self, attention: impl Fn(&mut Window, &mut App) + 'static) {
        self.attention = Rc::new(attention);
    }

    /// Whether the system shows a notification when something is asked while
    /// the window is not active.
    pub fn set_notify(&mut self, on: bool, cx: &mut Context<Self>) {
        self.notify = on;
        if !on {
            self.withdraw(cx);
        }
    }

    /// Says which host is asked about and what kind of action it is, never the
    /// command: the system keeps notifications unencrypted, and shows them
    /// to anyone at the screen.
    fn announce(&mut self, cx: &mut Context<Self>) {
        let waiting = self.agents.read(cx).waiting();
        let Some(last) = waiting.last().filter(|_| self.notify) else {
            return;
        };
        let (title, host) = match last {
            Waiting::Request(request) => {
                (request.action.ask_title().to_string(), &request.host_name)
            }
            Waiting::Question(question) => {
                (question_title(question).to_string(), &question.host_name)
            }
        };
        let body = match waiting.len() {
            1 => t!("{host}. Нажми, чтобы посмотреть и ответить.", host = host),
            count => t!(
                "{host}. Всего ждут ответа: {count}.",
                host = host,
                count = count
            ),
        };
        self.announced = Some(cx.background_executor().now());
        cx.show_system_notification(SystemNotification {
            tag: NOTIFICATION.into(),
            title: title.into(),
            body: body.into(),
            actions: Vec::new(),
        });
    }

    fn withdraw(&mut self, cx: &mut Context<Self>) {
        if self.announced.take().is_some() {
            cx.dismiss_system_notification(NOTIFICATION).detach();
        }
    }

    /// The notification about a request came less than `time` ago and is still
    /// out: another one now would push it off the screen.
    pub(crate) fn announced_within(&self, time: Duration, cx: &App) -> bool {
        let now = cx.background_executor().now();
        self.announced
            .is_some_and(|at| now.saturating_duration_since(at) < time)
    }

    /// The buttons answer clicks.
    pub fn is_armed(&self) -> bool {
        self.armed
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let front = self.agents.read(cx).front().cloned();
        let key = front.as_ref().map(key_of);
        cx.notify();
        if key.is_none() {
            self.withdraw(cx);
        }
        if key == self.shown {
            return;
        }
        self.shown = key;
        self.error = None;
        // The term was chosen for the request that is gone. The keyboard does
        // not go back to the terminal: the rest of the number would follow.
        self.lending = None;
        self.input_watch.clear();
        self.inputs = match &front {
            Some(Waiting::Question(question)) => match &question.ask {
                ConnectAsk::HostKey(_) | ConnectAsk::Store => Vec::new(),
                ConnectAsk::Secret(_) => {
                    vec![cx.new(|cx| InputState::new(window, cx).masked(true))]
                }
                ConnectAsk::Prompt(prompt) => prompt
                    .prompts
                    .iter()
                    .map(|line| cx.new(|cx| InputState::new(window, cx).masked(!line.echo)))
                    .collect(),
            },
            _ => Vec::new(),
        };
        for (at, input) in self.inputs.iter().enumerate() {
            self.input_watch.push(cx.subscribe_in(
                input,
                window,
                move |this, _, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        match this.inputs.get(at + 1) {
                            Some(next) => next.update(cx, |input, cx| input.focus(window, cx)),
                            None => this.answer(true, cx),
                        }
                    }
                },
            ));
        }
        self.arming = None;
        self.armed = false;
        if key.is_some() {
            self.rest(cx);
        }
    }

    /// The buttons ignore clicks for [`GUARD`].
    fn rest(&mut self, cx: &mut Context<Self>) {
        self.armed = false;
        self.arming = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(GUARD).await;
            this.update(cx, |this, cx| {
                this.armed = true;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// To the choice of a term and back. Nothing chosen is kept.
    fn turn(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.armed {
            return;
        }
        self.leave_amount(window, cx);
        self.error = None;
        self.lending = forward.then(|| {
            let amount = cx.new(|cx| InputState::new(window, cx));
            // Enter in the field is not an answer: it only types.
            let watch = cx.subscribe(&amount, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            });
            let clock = cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(5)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            });
            Lending {
                choice: None,
                amount,
                hours: false,
                before: None,
                _watch: watch,
                _clock: clock,
            }
        });
        self.rest(cx);
    }

    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        if !self.armed {
            return;
        }
        if choice != Choice::Own {
            self.leave_amount(window, cx);
        }
        let Some(lending) = &mut self.lending else {
            return;
        };
        if choice == Choice::Own && lending.choice != Some(Choice::Own) {
            lending.before = window.focused(cx);
            // The person asked for the field, and types the number next.
            lending
                .amount
                .update(cx, |amount, cx| amount.focus(window, cx));
        }
        lending.choice = Some(choice);
        cx.notify();
    }

    /// Gives the keyboard back to where it was, if the field has it.
    fn leave_amount(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(lending) = &mut self.lending else {
            return;
        };
        if lending.amount.focus_handle(cx).is_focused(window)
            && let Some(before) = lending.before.take()
        {
            before.focus(window, cx);
        }
    }

    fn give(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(Key::Request(id)), true, Some(lending)) = (self.shown, self.armed, &self.lending)
        else {
            return;
        };
        let Ok(term) = lending.term(cx) else {
            return;
        };
        self.leave_amount(window, cx);
        let result = self
            .agents
            .update(cx, |agents, cx| agents.approve_for(id, term, cx));
        self.failed(result, cx);
    }

    fn failed(&mut self, result: Result<(), DecisionError>, cx: &mut Context<Self>) {
        self.error = match result {
            Ok(()) | Err(DecisionError::Gone) => None,
            Err(error) => Some(error.to_string().into()),
        };
        cx.notify();
    }

    fn decide(&mut self, decision: Decision, cx: &mut Context<Self>) {
        let Some(Key::Request(id)) = self.shown else {
            return;
        };
        if !self.armed {
            return;
        }
        let result = self.agents.update(cx, |agents, cx| match decision {
            Decision::Approve => agents.approve(id, cx),
            Decision::Deny => agents.deny(id, cx),
            Decision::Always => agents.allow_always(id, cx),
        });
        self.failed(result, cx);
    }

    fn answer(&mut self, accept: bool, cx: &mut Context<Self>) {
        let Some(Key::Question(id)) = self.shown else {
            return;
        };
        if !self.armed {
            return;
        }
        let question = self
            .agents
            .read(cx)
            .waiting()
            .iter()
            .find_map(|waiting| match waiting {
                Waiting::Question(question) if question.id == id => Some(question.clone()),
                _ => None,
            });
        let Some(question) = question else {
            return;
        };
        let typed: Vec<String> = self
            .inputs
            .iter()
            .map(|input| input.read(cx).value().to_string())
            .collect();
        let answer = match &question.ask {
            ConnectAsk::HostKey(_) => ConnectAnswer::TrustHostKey(accept),
            ConnectAsk::Secret(_) => {
                let secret = typed.into_iter().next().unwrap_or_default();
                if accept && secret.is_empty() {
                    return;
                }
                ConnectAnswer::Secret(accept.then(|| SecretText::new(secret)))
            }
            ConnectAsk::Prompt(_) => ConnectAnswer::Prompt(accept.then_some(typed)),
            ConnectAsk::Store => ConnectAnswer::GiveUp,
        };
        self.agents
            .update(cx, |agents, cx| agents.answer(id, answer, cx));
    }

    fn request_body(&self, request: &Request, cx: &Context<Self>) -> (Vec<AnyElement>, AnyElement) {
        let theme = cx.theme();
        let mut body = Vec::new();
        let subject: SharedString = match request.action {
            Action::ReadTerminal => t!("Весь текст терминала, открытого для этого хоста.").into(),
            _ => request.shown.text.clone().into(),
        };
        body.push(match (&request.container, request.action) {
            (Some(container), _) => container_block(container, subject, cx),
            (None, Action::ReadTerminal) => text("request-subject", subject)
                .text_color(theme.muted_foreground)
                .into_any_element(),
            (None, _) => code("request-subject", request.id, subject, 150., cx).into_any_element(),
        });
        if let Some(snippet) = &request.snippet {
            body.push(dim(t!("Сниппет «{}»", reveal(snippet).text), cx).into_any_element());
        }
        if request.shown.hidden {
            body.push(
                warning(
                    "request-warning",
                    t!("Здесь есть невидимые символы или переносы строк. Они показаны метками ⟦…⟧: \
                     проверь, что выполнится именно то, что ты видишь."),
                    cx,
                )
                .into_any_element(),
            );
        }
        if let (Some(content), Some(shown)) = (&request.content, &request.content_shown) {
            body.push(
                dim(t!("Новое содержимое файла, {}:", bytes(content.len())), cx).into_any_element(),
            );
            let shown_text: SharedString = match shown.text.is_empty() {
                true => t!("(пустой файл)").into(),
                false => shown.text.clone().into(),
            };
            let content = code("request-content", request.id, shown_text, 130., cx);
            body.push(content.into_any_element());
            if shown.hidden {
                body.push(
                    warning(
                        "request-content-warning",
                        t!("В содержимом есть невидимые символы. Они показаны метками ⟦…⟧."),
                        cx,
                    )
                    .into_any_element(),
                );
            }
        }
        let reason: SharedString = match request.reason.trim().is_empty() {
            true => t!("Агент не объяснил, зачем это нужно.").into(),
            false => t!("Агент объясняет: {}", request.reason).into(),
        };
        body.push(
            text("request-reason", reason)
                .text_size(px(13.))
                .text_color(theme.muted_foreground)
                .into_any_element(),
        );
        if request.action.changes_a_container() {
            let text_of = t!("После этого агент получит состояние и последние 20 строк логов");
            body.push(
                text("request-after", text_of)
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .into_any_element(),
            );
        }
        let confirming = self.agents.read(cx).is_confirming(request.id);
        body.extend(self.troubles(request, cx));
        let off = !self.armed;
        let buttons = h_flex()
            .flex_wrap()
            .justify_end()
            .gap_2()
            // Apart from the others: it opens a step and allows nothing.
            .when(request.production, |row| {
                row.child(
                    Button::new("request-for-time")
                        .icon(IconName::Timer)
                        .label(t!("На время…"))
                        .disabled(off || confirming)
                        .on_click(cx.listener(|this, _, window, cx| this.turn(true, window, cx))),
                )
                .child(div().flex_1())
            })
            .when(request.can_allow_always, |row| {
                let label: SharedString = match &request.container {
                    // The rule is for this name, and the button says so.
                    Some(container) => t!("Всегда для {name}", name = short_name(container)).into(),
                    None => t!("Разрешать всегда").into(),
                };
                row.child(
                    Button::new("request-always")
                        .label(label.clone())
                        .accessibility_label(label)
                        .disabled(off)
                        .on_click(cx.listener(|this, _, _, cx| this.decide(Decision::Always, cx))),
                )
            })
            .child(
                Button::new("request-deny")
                    .label(t!("Отклонить"))
                    .disabled(off)
                    .on_click(cx.listener(|this, _, _, cx| this.decide(Decision::Deny, cx))),
            )
            .child(
                Button::new("request-allow")
                    .primary()
                    .label(match confirming {
                        true => t!("Жду подтверждения…"),
                        // The button says what will be done.
                        false => match request.action {
                            Action::DockerStart => t!("Запустить"),
                            Action::DockerStop => t!("Остановить##docker"),
                            Action::DockerRestart => t!("Перезапустить"),
                            _ => t!("Разрешить"),
                        },
                    })
                    .disabled(off || confirming)
                    .on_click(cx.listener(|this, _, _, cx| this.decide(Decision::Approve, cx))),
            )
            .into_any_element();
        (body, buttons)
    }

    /// Why the last answer allowed nothing.
    fn troubles(&self, request: &Request, cx: &App) -> Vec<AnyElement> {
        let mut found = Vec::new();
        if let Some(why) = self.agents.read(cx).unconfirmed(request.id) {
            let text = t!("Не разрешено: {why}. Запрос ещё ждёт ответа.", why = why);
            found.push(warning("request-unconfirmed", text, cx).into_any_element());
        }
        if let Some(error) = &self.error {
            found.push(warning("request-error", error.clone(), cx).into_any_element());
        }
        found
    }

    /// The second step: for how long, and what exactly that opens.
    fn lending_body(
        &self,
        request: &Request,
        lending: &Lending,
        cx: &Context<Self>,
    ) -> (Vec<AnyElement>, AnyElement) {
        let theme = cx.theme();
        let agents = self.agents.read(cx);
        let confirming = agents.is_confirming(request.id);
        // The question of the system names the term: it stays as it is.
        let off = !self.armed || confirming;
        let term = lending.term(cx);
        let mut body = Vec::new();

        let segment = |id: &'static str, label: &'static str, on: bool| {
            Button::new(id)
                .ghost()
                .flex_1()
                .h(px(30.))
                .label(label)
                .selected(on)
                .disabled(off)
                .border_1()
                .border_color(match on {
                    true => theme.danger,
                    false => transparent_black(),
                })
        };
        let segments = || {
            h_flex()
                .p(px(2.))
                .gap(px(2.))
                .rounded(px(6.))
                .bg(theme.sidebar)
        };
        let choices = [
            (Choice::Quarter, "pass-quarter", t!("15 минут")),
            (Choice::Hour, "pass-hour", t!("1 час")),
            (Choice::Own, "pass-own", t!("Своё…")),
        ];
        body.push(
            segments()
                .children(choices.map(|(choice, id, label)| {
                    segment(id, label, lending.choice == Some(choice)).on_click(
                        cx.listener(move |this, _, window, cx| this.choose(choice, window, cx)),
                    )
                }))
                .into_any_element(),
        );
        if lending.choice == Some(Choice::Own) {
            let units = [
                (false, "pass-minutes", t!("минут")),
                (true, "pass-hours", t!("часов")),
            ];
            body.push(
                h_flex()
                    .gap_2()
                    .child(
                        div().w(px(110.)).flex_none().child(
                            Input::new(&lending.amount)
                                .id("pass-amount")
                                .aria_label(t!("На сколько"))
                                .disabled(confirming),
                        ),
                    )
                    .child(
                        segments()
                            .flex_1()
                            .children(units.map(|(hours, id, label)| {
                                segment(id, label, lending.hours == hours).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if let Some(lending) = &mut this.lending {
                                            lending.hours = hours;
                                            cx.notify();
                                        }
                                    },
                                ))
                            })),
                    )
                    .into_any_element(),
            );
        }
        match term {
            Ok(term) => {
                let now = SystemTime::now();
                let until = moment(now + term, now, &TimeZone::system());
                body.push(
                    text("pass-until", t!("Доступ до {moment}", moment = until))
                        .font_weight(FontWeight::SEMIBOLD)
                        .into_any_element(),
                );
            }
            // Said by the button itself.
            Err(NoTerm::NotChosen) => {}
            Err(why) => body.push(
                text("pass-why", why.text())
                    .text_size(px(13.))
                    .text_color(match why {
                        NoTerm::Empty => theme.muted_foreground,
                        _ => theme.danger,
                    })
                    .into_any_element(),
            ),
        }

        let may = |icon: IconName, words: &'static str| {
            h_flex()
                .items_start()
                .gap(px(9.))
                .child(
                    Icon::new(icon)
                        .size(px(15.))
                        .mt(px(3.))
                        .flex_none()
                        .text_color(theme.muted_foreground),
                )
                .child(div().flex_1().min_w_0().child(words))
        };
        body.push(
            v_flex()
                .gap(px(5.))
                .text_size(px(13.))
                .child(text(
                    "pass-all",
                    t!(
                        "Всё это на {host} он будет делать без вопросов:",
                        host = request.host_name
                    ),
                ))
                .child(may(
                    IconName::Terminal,
                    t!("выполнять любые команды и читать терминал"),
                ))
                .child(may(IconName::File, t!("читать и записывать файлы")))
                .child(may(
                    IconName::Box,
                    t!("читать логи, запускать и останавливать контейнеры"),
                ))
                .into_any_element(),
        );

        // Everything this agent has waiting for the host goes at once, also
        // what the person has not seen on the card yet.
        let covered = agents.waiting().iter().filter_map(|waiting| match waiting {
            Waiting::Request(other)
                if other.agent.id == request.agent.id
                    && other.host_id == request.host_id
                    && other.host_target == request.host_target =>
            {
                Some(other)
            }
            _ => None,
        });
        const NOW: [&str; 4] = ["pass-now-0", "pass-now-1", "pass-now-2", "pass-now-3"];
        let covered = covered.enumerate().map(|(at, other)| {
            let what = other.action.title();
            let line: SharedString = match other.action {
                Action::ReadTerminal => what.into(),
                Action::RunCommand => other.shown.text.clone().into(),
                _ => format!("{what}: {}", other.shown.text).into(),
            };
            let id = NOW[at.min(NOW.len() - 1)];
            code(id, other.id, line, 76., cx)
        });
        body.push(
            v_flex()
                .flex_none()
                .gap(px(5.))
                .child(dim(t!("Сразу выполнится и то, что ждёт сейчас:"), cx).text_size(px(13.)))
                .children(covered)
                .into_any_element(),
        );
        body.push(
            text(
                "pass-ends",
                t!(
                    "Кончится раньше, если агент отключится, ты изменишь хост, закроешь Boxfish, \
                     нажмёшь «Забрать» или «Остановить всё»."
                ),
            )
            .text_size(px(13.))
            .text_color(theme.muted_foreground)
            .into_any_element(),
        );
        body.extend(self.troubles(request, cx));

        let label: SharedString = match term {
            _ if confirming => t!("Жду подтверждения…").into(),
            Ok(term) => t!("Дать доступ на {term}", term = term_text(term)).into(),
            Err(_) => NoTerm::NotChosen.text().into(),
        };
        let buttons = h_flex()
            .flex_wrap()
            .justify_end()
            .gap_2()
            .child(
                Button::new("pass-back")
                    .label(t!("Назад"))
                    .disabled(off)
                    .on_click(cx.listener(|this, _, window, cx| this.turn(false, window, cx))),
            )
            .child(
                Button::new("pass-give")
                    .when(term.is_ok(), |button| button.danger())
                    .label(label.clone())
                    .accessibility_label(label)
                    .disabled(off || term.is_err())
                    .on_click(cx.listener(|this, _, window, cx| this.give(window, cx))),
            )
            .into_any_element();
        (body, buttons)
    }

    fn question_body(
        &self,
        question: &ConnectQuestion,
        cx: &Context<Self>,
    ) -> (Vec<AnyElement>, AnyElement) {
        let theme = cx.theme();
        let mut body = Vec::new();
        let mut ok = Button::new("question-ok").primary();
        match &question.ask {
            ConnectAsk::Store => body.push(
                text("question-store", waits_for_agent_text())
                    .text_color(theme.muted_foreground)
                    .into_any_element(),
            ),
            ConnectAsk::HostKey(prompt) => {
                let explain = match &prompt.kind {
                    HostKeyKind::New => {
                        ok = ok.label(t!("Доверять и подключиться"));
                        t!("Раньше ты сюда не подключался. Сверь отпечаток с тем, что видно на самом \
                         сервере.")
                            .to_string()
                    }
                    HostKeyKind::OtherAlgorithm { known } => {
                        ok = ok.danger().label(t!("Доверять новому ключу"));
                        t!(
                            "Для этого сервера записан ключ {}, а сейчас он предъявил {}. Сравнить \
                             их нельзя. Так бывает после обновления сервера, но так же выглядит \
                             подмена. Доверяй, только если отпечаток совпал с тем, что видно на \
                             самом сервере.",
                            known.join(", "),
                            prompt.algorithm
                        )
                    }
                };
                body.push(dim(explain, cx).into_any_element());
                let print = format!("{} {}", prompt.algorithm, prompt.fingerprint);
                let print = code("question-fingerprint", question.id, print.into(), 80., cx);
                body.push(print.into_any_element());
            }
            ConnectAsk::Secret(prompt) => {
                ok = ok.label(t!("Подключиться"));
                let (label, wrong) = match &prompt.kind {
                    SecretKind::Password => {
                        (t!("Пароль"), t!("Пароль не подошёл. Попробуй ещё раз."))
                    }
                    SecretKind::Passphrase { .. } => (
                        t!("Пароль ключа"),
                        t!("Пароль не подошёл к ключу. Попробуй ещё раз."),
                    ),
                };
                if let SecretKind::Passphrase { key_path, .. } = &prompt.kind {
                    body.push(
                        dim(key_path.clone(), cx)
                            .font_family(theme.mono_font_family.clone())
                            .text_size(px(13.))
                            .into_any_element(),
                    );
                }
                if prompt.retry {
                    body.push(warning("question-wrong", wrong, cx).into_any_element());
                }
                body.push(
                    dim(
                        t!("Агент не увидит то, что ты введёшь. Boxfish не запоминает этот ответ."),
                        cx,
                    )
                    .into_any_element(),
                );
                if let Some(input) = self.inputs.first() {
                    body.push(
                        Input::new(input)
                            .id("question-secret")
                            .aria_label(label)
                            .mask_toggle()
                            .into_any_element(),
                    );
                }
            }
            ConnectAsk::Prompt(prompt) => {
                ok = ok.label(t!("Ответить"));
                for line in [&prompt.name, &prompt.instructions] {
                    if !line.trim().is_empty() {
                        body.push(dim(reveal(line).text, cx).into_any_element());
                    }
                }
                for (at, (line, input)) in prompt.prompts.iter().zip(&self.inputs).enumerate() {
                    let label: SharedString = reveal(line.text.trim()).text.into();
                    body.push(
                        v_flex()
                            .gap_1()
                            .child(dim(label.clone(), cx).text_size(px(13.)))
                            .child(
                                Input::new(input)
                                    .id(SharedString::from(format!("question-answer-{at}")))
                                    .aria_label(label),
                            )
                            .into_any_element(),
                    );
                }
            }
        }
        let off = !self.armed;
        let buttons = h_flex()
            .flex_wrap()
            .justify_end()
            .gap_2()
            .child(
                Button::new("question-cancel")
                    .label(t!("Отмена"))
                    .disabled(off)
                    .on_click(cx.listener(|this, _, _, cx| this.answer(false, cx))),
            )
            // The answer is given to the system, not here.
            .when(question.ask != ConnectAsk::Store, |row| {
                row.child(
                    ok.disabled(off)
                        .on_click(cx.listener(|this, _, _, cx| this.answer(true, cx))),
                )
            })
            .into_any_element();
        (body, buttons)
    }
}

/// A container's name for a button.
fn short_name(container: &Container) -> String {
    let name = reveal(&container.name).text;
    match name.char_indices().nth(28) {
        Some((at, _)) => format!("{}…", &name[..at]),
        None => name,
    }
}

/// Which container it is and how it was doing, over the exact command.
fn container_block(container: &Container, command: SharedString, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let color = match container.state {
        ContainerState::Restarting | ContainerState::Dead => theme.danger,
        _ if container.unhealthy => theme.danger,
        ContainerState::Running => theme.success,
        _ => theme.muted_foreground.opacity(0.6),
    };
    let state = container.state_text();
    let about: SharedString = match &container.project {
        Some(project) => t!(
            "проект {project}, {state}",
            project = reveal(project).text,
            state = state
        )
        .into(),
        None => state.into(),
    };
    v_flex()
        .flex_none()
        .min_w_0()
        .gap(px(6.))
        .px(px(11.))
        .py(px(9.))
        .rounded(px(6.))
        .bg(theme.sidebar)
        .child(
            h_flex()
                .flex_wrap()
                .gap_x_2()
                .child(div().flex_none().size(px(8.)).rounded_full().bg(color))
                .child(
                    text("request-container", reveal(&container.name).text)
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(text("request-state", about).text_color(theme.muted_foreground)),
        )
        .child(
            text("request-subject", command)
                .font_family(theme.mono_font_family.clone())
                .text_size(px(12.))
                .text_color(theme.muted_foreground),
        )
        .into_any_element()
}

fn question_title(question: &ConnectQuestion) -> String {
    let (title, jump) = match &question.ask {
        ConnectAsk::HostKey(prompt) => {
            let title = match prompt.kind {
                HostKeyKind::New => t!("Новый сервер"),
                HostKeyKind::OtherAlgorithm { .. } => t!("Сервер показал ключ другого типа"),
            };
            (title, &prompt.jump)
        }
        ConnectAsk::Secret(prompt) => {
            let title = match prompt.kind {
                SecretKind::Password => t!("Нужен пароль"),
                SecretKind::Passphrase { .. } => t!("Нужен пароль ключа"),
            };
            (title, &prompt.jump)
        }
        ConnectAsk::Prompt(prompt) => (t!("Сервер спрашивает"), &prompt.jump),
        ConnectAsk::Store => (waits_text(), &None),
    };
    match jump {
        // The host itself is named beside the title.
        Some(jump) => t!("{}: промежуточный «{}»", title, jump.name),
        None => title.into(),
    }
}

/// Also only the agent's words, and said so.
pub(crate) fn claims(role: &str, project: &str) -> String {
    let role = match role.is_empty() {
        true => t!("роль не указана").to_string(),
        false => t!("роль «{role}»", role = role),
    };
    match project.is_empty() {
        true => t!("По словам агента: {role}", role = role),
        false => t!(
            "По словам агента: {role}, проект «{project}»",
            role = role,
            project = project
        ),
    }
}

/// The name is only what the program said about itself.
pub(crate) fn claimed(agent: &AgentInfo) -> String {
    match agent.claimed_name.trim().is_empty() {
        true => t!("Агент не назвал себя").into(),
        false => t!(
            "Называет себя: {} {}",
            agent.claimed_name,
            agent.claimed_version
        )
        .trim_end()
        .to_string(),
    }
}

pub(crate) fn bytes(count: usize) -> String {
    match count {
        0..1024 => t!("{count} Б", count = count),
        1024..1_048_576 => t!("{} КБ", format_args!("{:.1}", count as f64 / 1024.)),
        _ => t!("{} МБ", format_args!("{:.1}", count as f64 / 1_048_576.)),
    }
}

/// Text a test can read back.
pub(crate) fn text(id: &'static str, text: impl Into<SharedString>) -> Div {
    let text = text.into();
    div().min_w_0().child(
        div()
            .id(id)
            .role(Role::Label)
            .test_support()
            .aria_label(text.clone())
            .child(text),
    )
}

pub(crate) fn dim(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .min_w_0()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

fn warning(id: &'static str, message: impl Into<SharedString>, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .items_start()
        .gap_2()
        .text_size(px(13.))
        .text_color(theme.danger)
        .child(
            Icon::new(IconName::TriangleAlert)
                .size(px(15.))
                .mt(px(2.))
                .flex_none(),
        )
        .child(text(id, message).flex_1())
}

/// Room the card leaves under and over itself.
const BELOW: f32 = 34.;
const ABOVE: f32 = 48.;

/// Exact text in the terminal's font, scrolling when it is long. `of` tells
/// whose text it is: each box of each owner keeps its own place.
pub(crate) fn code(
    id: &'static str,
    of: impl std::fmt::Debug,
    shown: SharedString,
    max_height: f32,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    text(id, shown)
        .id(SharedString::from(format!("{id}-box")))
        .flex_none()
        .max_h(px(max_height))
        .px(px(11.))
        .py(px(9.))
        .rounded(px(6.))
        .bg(theme.sidebar)
        .font_family(theme.mono_font_family.clone())
        .text_size(px(13.))
        .overflow_y_scrollbar()
        // Without an id of its own every box would share one position: the
        // default is the line of code that made it.
        .id(SharedString::from(format!("{id}-scroll-{of:?}")))
}

impl Render for RequestCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let agents = self.agents.read(cx);
        let count = agents.waiting().len();
        let front = agents.front().cloned();
        let Some(front) = front.filter(|front| Some(key_of(front)) == self.shown) else {
            return div().into_any_element();
        };
        let about = match key_of(&front) {
            Key::Request(id) => bot::Key::Request(id),
            Key::Question(id) => bot::Key::Question(id),
        };
        let phone = agents.telegram_status().waiting.get(&about).copied();
        let theme = cx.theme();
        let view = window.viewport_size();
        let lending = self.lending.as_ref();
        let strips = strips_height(agents.passes().len());
        let (title, agent, host, target, production) = match &front {
            Waiting::Request(request) => (
                match lending {
                    Some(_) => t!("Дать агенту полный доступ на время?").to_string(),
                    None => request.action.ask_title().to_string(),
                },
                &request.agent,
                request.host_name.clone(),
                request.host_target.clone(),
                request.production,
            ),
            Waiting::Question(question) => (
                question_title(question),
                &question.agent,
                question.host_name.clone(),
                String::new(),
                false,
            ),
        };
        let host_line: SharedString = match &front {
            Waiting::Request(_) => t!("на {host}", host = host).into(),
            Waiting::Question(_) => t!("Агент подключается к {host}", host = host).into(),
        };
        let header = h_flex()
            .items_start()
            .gap(px(10.))
            .child(
                h_flex()
                    .flex_none()
                    .size(px(28.))
                    .justify_center()
                    .rounded(px(7.))
                    .bg(theme.border)
                    .child(Icon::new(IconName::Bot).size(px(16.))),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        text("card-title", title)
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_height(px(20.)),
                    )
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_x_2()
                            .text_size(px(13.))
                            .child(text("card-host", host_line))
                            .when(!target.is_empty(), |row| {
                                row.child(
                                    dim(target, cx)
                                        .font_family(theme.mono_font_family.clone())
                                        .text_size(px(12.)),
                                )
                            })
                            .when(production, |row| {
                                row.child(
                                    text("card-production", t!("боевой сервер"))
                                        .text_color(theme.danger),
                                )
                            }),
                    )
                    .child(
                        text("card-agent", claimed(agent))
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground),
                    )
                    .children(match &front {
                        Waiting::Request(request) => Some(
                            text("card-claims", claims(&request.role, &request.project))
                                .text_size(px(12.))
                                .text_color(theme.muted_foreground),
                        ),
                        Waiting::Question(_) => None,
                    })
                    .children(phone.map(|phone| {
                        let line = match phone {
                            OnPhone::Later => {
                                t!("Придёт в Telegram, когда отойдёшь от компьютера")
                            }
                            OnPhone::Sent => t!("Отправлено в Telegram"),
                        };
                        text("card-phone", line)
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                    })),
            )
            .when(count > 1, |row| {
                row.child(
                    text("card-counter", t!("1 из {count}", count = count))
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .whitespace_nowrap(),
                )
            });
        // The buttons stay in place when the text above them has to scroll.
        let (body, buttons) = match &front {
            Waiting::Request(request) => match lending {
                Some(lending) => self.lending_body(request, lending, cx),
                None => self.request_body(request, cx),
            },
            Waiting::Question(question) => self.question_body(question, cx),
        };
        div()
            .id("agent-card")
            .test_support()
            .occlude()
            .absolute()
            .right(px(16.))
            // Above the status bar of a terminal, below the title bar.
            .bottom(px(BELOW))
            .w((view.width - px(32.)).min(px(460.)))
            .max_h(view.height - px(BELOW + ABOVE + strips))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(10.))
            .border_1()
            .border_color(if production {
                theme.danger
            } else {
                theme.border
            })
            .bg(theme.popover)
            .shadow_lg()
            .child(
                v_flex()
                    .id("agent-card-body")
                    .min_h_0()
                    .p(px(16.))
                    .pb(px(6.))
                    .gap(px(10.))
                    .child(header)
                    .children(body)
                    .overflow_y_scrollbar()
                    // The next one in front starts from its top.
                    .id(SharedString::from(match key_of(&front) {
                        Key::Request(id) if self.lending.is_some() => {
                            format!("agent-card-lending-{id:?}")
                        }
                        Key::Request(id) => format!("agent-card-request-{id:?}"),
                        Key::Question(id) => format!("agent-card-question-{id:?}"),
                    })),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(16.))
                    .pt(px(8.))
                    .pb(px(16.))
                    // Nothing in the text above may push it out of sight.
                    .children(lending.map(|_| {
                        warning(
                            "pass-danger",
                            t!("Агент сможет удалять данные: Boxfish не спросит"),
                            cx,
                        )
                        .font_weight(FontWeight::SEMIBOLD)
                        .pb(px(10.))
                    }))
                    .child(buttons),
            )
            .into_any_element()
    }
}
