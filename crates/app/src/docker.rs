//! The containers of a tab's server: the pane beside the terminal, the looks
//! at the server while it is watched, and the actions on a container.

use crate::container::Place;
use crate::docker_log::{ContainerEvent, ContainerLog};
use crate::session::{SessionTab, TabEvent};
use boxfish_core::{
    model::Environment,
    ssh::{
        Container, ContainerId, ContainerState, DockerAction, DockerError, Session, SshError,
        Usage, group,
    },
};
use boxfish_files::paths::size_text;
use gpui_kit::{
    component::{ActiveTheme as _, Sizable as _, button::Button, h_flex, spinner::Spinner, v_flex},
    prelude::FluentBuilder as _,
    *,
};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// Between two looks at a server that answers quickly.
const EVERY: Duration = Duration::from_secs(5);
const LONGEST: Duration = Duration::from_secs(60);
/// How often the tab asks itself whether it is time to look.
const TICK: Duration = Duration::from_millis(250);

/// The pause after a look that took this long, `failures` of them in a row.
pub fn pause(took: Duration, failures: u32) -> Duration {
    let slow = (took * 4).max(EVERY);
    let failed = EVERY * 2_u32.saturating_pow(failures.min(4));
    slow.max(if failures > 0 { failed } else { EVERY })
        .min(LONGEST)
}

/// Why there is no list, or why it is not fresh.
#[derive(Clone, Debug, PartialEq)]
pub enum Problem {
    Docker(DockerError),
    Ssh(SharedString),
}

pub enum DockerEvent {
    Open(Container),
    /// The connection is gone and the person wants it back.
    Connect,
}

pub struct DockerPanel {
    session: Option<Session>,
    /// Grows with every change of the connection: answers of the old one are
    /// dropped.
    epoch: u64,
    user: SharedString,
    list: Option<Vec<Container>>,
    usage: HashMap<String, Usage>,
    problem: Option<Problem>,
    selected: Option<ContainerId>,
    /// When to look next; `None` is at once.
    due: Option<Instant>,
    failures: u32,
}

impl EventEmitter<DockerEvent> for DockerPanel {}

impl DockerPanel {
    fn new(session: Option<Session>, user: SharedString) -> Self {
        Self {
            session,
            epoch: 0,
            user,
            list: None,
            usage: HashMap::new(),
            problem: None,
            selected: None,
            due: None,
            failures: 0,
        }
    }

    pub fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// `None` while there is no list; otherwise whether the container is in it.
    pub fn container(&self, id: &ContainerId) -> Option<Option<&Container>> {
        let list = self.list.as_ref()?;
        Some(list.iter().find(|container| container.id == *id))
    }

    pub fn list(&self) -> Option<&[Container]> {
        self.list.as_deref()
    }

    #[cfg(test)]
    pub fn problem(&self) -> Option<&Problem> {
        self.problem.as_ref()
    }

    pub fn select(&mut self, id: Option<ContainerId>, cx: &mut Context<Self>) {
        self.selected = id;
        cx.notify();
    }

    pub fn set_session(&mut self, session: Option<Session>, cx: &mut Context<Self>) {
        if session.is_none() && self.session.is_none() {
            return;
        }
        self.session = session;
        self.epoch += 1;
        self.list = None;
        self.usage.clear();
        self.problem = None;
        self.failures = 0;
        self.due = None;
        cx.notify();
    }

    /// Looks again as soon as the last look is over.
    pub fn look_again(&mut self) {
        self.due = None;
    }

    fn take_list(
        &mut self,
        found: Result<Result<Vec<Container>, DockerError>, SshError>,
        cx: &mut Context<Self>,
    ) {
        let problem = match found {
            Ok(Ok(list)) => {
                self.list = Some(list);
                self.failures = 0;
                None
            }
            Ok(Err(error)) => {
                // These say there is nothing to show; a passing failure keeps
                // the list on the screen.
                if !matches!(error, DockerError::Failed(_)) {
                    self.list = None;
                }
                Some(Problem::Docker(error))
            }
            Err(error) => Some(Problem::Ssh(
                crate::app::capitalized(&error.to_string()).into(),
            )),
        };
        if problem.is_some() {
            self.failures += 1;
        }
        self.problem = problem;
        cx.notify();
    }

    fn take_usage(&mut self, usage: HashMap<String, Usage>, cx: &mut Context<Self>) {
        self.usage = usage;
        cx.notify();
    }

    fn usage_of(&self, id: &ContainerId) -> Option<Usage> {
        self.usage.get(id.as_str()).copied().or_else(|| {
            // Old versions give the beginning of an id.
            self.usage
                .iter()
                .find(|(short, _)| short.len() >= 12 && id.as_str().starts_with(short.as_str()))
                .map(|(_, usage)| *usage)
        })
    }

    fn row(&self, container: &Container, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let on = self.selected.as_ref() == Some(&container.id);
        let usage = (container.state == ContainerState::Running)
            .then(|| self.usage_of(&container.id))
            .flatten()
            .map(usage_text);
        let state = container.state_word();
        let spoken = match state {
            Some(state) => format!("{}, {state}", container.name),
            None => container.name.clone(),
        };
        let open = container.clone();
        v_flex()
            .id(SharedString::from(format!("container-{}", container.name)))
            .test_support()
            .role(Role::Button)
            .aria_label(spoken)
            .aria_selected(on)
            .tab_index(0)
            .w_full()
            .px(px(12.))
            .py(px(6.))
            .cursor_pointer()
            .map(|this| match on {
                true => this.bg(theme.list_active),
                false => this.hover(|this| this.bg(theme.list_hover)),
            })
            .focus_visible(|this| this.bg(theme.list_hover))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_none()
                            .size(px(8.))
                            .rounded_full()
                            .bg(dot(container, cx)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(container.name.clone()),
                    )
                    .children(usage.map(|usage| {
                        div()
                            .flex_none()
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .child(usage)
                    })),
            )
            .child(
                h_flex()
                    .w_full()
                    .pl(px(16.))
                    .gap_2()
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(theme.mono_font_family.clone())
                            .child(container.image.clone()),
                    )
                    .children(state.map(|state| div().flex_none().child(state))),
            )
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(DockerEvent::Open(open.clone()))))
    }

    /// A short text about why there is no list, and what to do.
    fn notice(
        &self,
        id: &'static str,
        title: &'static str,
        text: String,
        button: Option<AnyElement>,
        cx: &Context<Self>,
    ) -> AnyElement {
        v_flex()
            .id(id)
            .test_support()
            .aria_label(format!("{title}. {text}"))
            .p_4()
            .gap_2()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
            .child(div().text_color(cx.theme().muted_foreground).child(text))
            .children(button.map(|button| h_flex().child(button)))
            .into_any_element()
    }

    fn again(&self, cx: &Context<Self>) -> AnyElement {
        Button::new("docker-again")
            .small()
            .label(t!("Повторить"))
            .on_click(cx.listener(|this, _, _, cx| {
                this.look_again();
                cx.notify();
            }))
            .into_any_element()
    }

    fn explain(&self, problem: &Problem, cx: &Context<Self>) -> AnyElement {
        let again = Some(self.again(cx));
        let (id, title, text) = match problem {
            Problem::Docker(DockerError::NotInstalled) => (
                "docker-missing",
                t!("Docker не найден"),
                t!(
                    "На сервере нет команды docker. Установи его или проверь, что она есть в PATH \
                     при входе по SSH."
                )
                .to_string(),
            ),
            Problem::Docker(DockerError::Denied) => (
                "docker-denied",
                t!("Нет прав на Docker"),
                t!(
                    "Добавь пользователя в группу docker (sudo usermod -aG docker {user}) и \
                     подключись заново. Учти: эта группа даёт такие же права, как root.",
                    user = self.user
                ),
            ),
            Problem::Docker(DockerError::Down) => (
                "docker-down",
                t!("Docker не запущен"),
                t!(
                    "Служба Docker на сервере не отвечает. Запусти её, например: sudo systemctl \
                     start docker."
                )
                .to_string(),
            ),
            Problem::Docker(DockerError::Failed(words)) => {
                ("docker-failed", t!("Docker ответил ошибкой"), words.clone())
            }
            Problem::Ssh(words) => (
                "docker-failed",
                t!("Не получилось спросить"),
                words.to_string(),
            ),
        };
        self.notice(id, title, text, again, cx)
    }

    fn body(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        if self.session.is_none() {
            let connect = Button::new("docker-connect")
                .small()
                .label(t!("Подключиться снова"))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(DockerEvent::Connect)))
                .into_any_element();
            let text = t!("Список появится, когда соединение вернётся.").to_string();
            return vec![self.notice(
                "docker-lost",
                t!("Нет связи с сервером"),
                text,
                Some(connect),
                cx,
            )];
        }
        let Some(list) = &self.list else {
            return vec![match &self.problem {
                Some(problem) => self.explain(problem, cx),
                None => h_flex()
                    .id("docker-loading")
                    .test_support()
                    .p_4()
                    .gap_2()
                    .text_color(cx.theme().muted_foreground)
                    .child(Spinner::new().small())
                    .child(t!("Спрашиваю Docker…"))
                    .into_any_element(),
            }];
        };
        let mut parts: Vec<AnyElement> = Vec::new();
        // The list is from the last look that worked.
        if let Some(problem) = &self.problem {
            parts.push(self.explain(problem, cx));
        }
        if list.is_empty() {
            let text = t!("Запусти что-нибудь через docker run или docker compose up.");
            parts.push(self.notice(
                "docker-empty",
                t!("Контейнеров нет"),
                text.to_string(),
                None,
                cx,
            ));
        }
        for (project, containers) in group(list) {
            parts.push(
                div()
                    .px(px(12.))
                    .pt(px(9.))
                    .pb(px(3.))
                    .text_size(px(12.))
                    .text_color(cx.theme().muted_foreground)
                    .truncate()
                    .child(match project {
                        Some(project) => SharedString::from(project.to_string()),
                        None => t!("Без проекта").into(),
                    })
                    .into_any_element(),
            );
            parts.extend(
                containers
                    .into_iter()
                    .map(|container| self.row(container, cx).into_any_element()),
            );
        }
        parts
    }

    /// "3 из 5 работают".
    fn count(&self) -> Option<String> {
        let list = self.list.as_ref().filter(|list| !list.is_empty())?;
        let running = list
            .iter()
            .filter(|container| container.state == ContainerState::Running)
            .count();
        let word = boxfish_lang::form(running as u64, mark!("работает|работают|работают"));
        Some(t!("{} из {} {}", running, list.len(), word))
    }
}

impl Render for DockerPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let count = self.count();
        v_flex()
            .id("docker-panel")
            .test_support()
            .size_full()
            .min_w_0()
            .text_size(px(13.))
            .child(
                h_flex()
                    .flex_none()
                    .h(px(38.))
                    .px(px(12.))
                    .gap_2()
                    .whitespace_nowrap()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t!("Контейнеры")),
                    )
                    .children(count.map(|count| {
                        div()
                            .id("docker-count")
                            .test_support()
                            .aria_label(count.clone())
                            .flex_none()
                            .text_color(theme.muted_foreground)
                            .child(count)
                    })),
            )
            .child(
                v_flex()
                    .id("docker-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(self.body(cx)),
            )
    }
}

fn usage_text(usage: Usage) -> String {
    let cpu = usage.cpu.map(|cpu| format!("{}%", cpu.round()));
    let memory = usage.memory.map(size_text);
    [cpu, memory]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

fn dot(container: &Container, cx: &App) -> Hsla {
    use ContainerState::*;
    let theme = cx.theme();
    match container.state {
        Restarting | Dead => theme.danger,
        _ if container.unhealthy => theme.danger,
        Running => theme.success,
        Paused => theme.yellow,
        Created | Exited | Removing | Unknown => theme.muted_foreground.opacity(0.6),
    }
}

/// An action the person asked for, with the connection it was asked on.
#[derive(Clone, Debug)]
pub struct DockerRequest {
    pub action: DockerAction,
    pub id: ContainerId,
    pub name: String,
    since: Option<Instant>,
}

fn verb(action: DockerAction) -> &'static str {
    match action {
        DockerAction::Start => t!("Запустить"),
        DockerAction::Stop => t!("Остановить##docker"),
        DockerAction::Restart => t!("Перезапустить"),
    }
}

/// Whether the person is asked first.
pub fn asks(action: DockerAction, production: bool) -> bool {
    production || action != DockerAction::Start
}

impl SessionTab {
    /// The panel of this tab; made when first wanted, with the looks at the
    /// server.
    pub(crate) fn docker_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<DockerPanel> {
        if let Some(panel) = &self.side.docker {
            return panel.clone();
        }
        let session = self.session().cloned();
        let user = SharedString::from(self.linked.user.clone());
        let panel = cx.new(|_| DockerPanel::new(session, user));
        self.side.watch_docker = Some(cx.subscribe_in(&panel, window, Self::on_docker_event));
        self.side.docker = Some(panel.clone());
        self.side.looking = Some(look(panel.clone(), window, cx));
        panel
    }

    /// An open log that waits for its container to run again. Only the list
    /// tells it when, and a log read on too late loses the lines beyond the
    /// tail it asks for.
    fn log_waits(&self, cx: &App) -> bool {
        let log = self.side.container.as_ref();
        log.is_some_and(|log| log.read(cx).waits())
    }

    /// Whether the tab shows the containers.
    fn watches_docker(&self) -> bool {
        let shown =
            self.side.pane == Some(crate::side::Pane::Docker) || self.side.container.is_some();
        self.active && shown && matches!(self.phase, crate::session::Phase::Live)
    }

    /// The connection of the tab came, changed or went.
    pub(crate) fn sync_docker(&mut self, cx: &mut Context<Self>) {
        let session = self.session().cloned();
        if let Some(panel) = &self.side.docker {
            panel.update(cx, |panel, cx| panel.set_session(session, cx));
        }
    }

    /// Another server from now on: nothing of the old one stays.
    pub(crate) fn drop_docker(&mut self) {
        self.side.docker = None;
        self.side.watch_docker = None;
        self.side.looking = None;
        self.close_container();
    }

    pub(crate) fn close_container(&mut self) {
        self.side.container = None;
        self.side.watch_container = None;
    }

    fn on_docker_event(
        &mut self,
        _: &Entity<DockerPanel>,
        event: &DockerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DockerEvent::Open(container) => self.open_container(container.clone(), window, cx),
            DockerEvent::Connect if self.inside.is_some() => self.enter_again(window, cx),
            DockerEvent::Connect => match self.is_retrying() {
                true => self.hurry(window, cx),
                false => self.start(window, cx),
            },
        }
    }

    /// The log of a container takes the place of the terminal.
    pub fn open_container(
        &mut self,
        container: Container,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = self.docker_panel(window, cx);
        panel.update(cx, |panel, cx| panel.select(Some(container.id.clone()), cx));
        let same = |log: &Entity<ContainerLog>| *log.read(cx).id() == container.id;
        if !self.side.container.as_ref().is_some_and(same) {
            let config = self.terminal_config();
            let log = cx.new(|cx| ContainerLog::new(panel, container, config, window, cx));
            let tile = self.tile;
            log.update(cx, |log, cx| log.set_room(tile.right, tile.down, cx));
            self.side.watch_container =
                Some(cx.subscribe_in(&log, window, Self::on_container_event));
            self.side.container = Some(log);
        }
        self.side.file_shown = false;
        self.search_open = false;
        self.focus_content(window, cx);
        cx.notify();
    }

    fn on_container_event(
        &mut self,
        log: &Entity<ContainerLog>,
        event: &ContainerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.side.container.as_ref() != Some(log) {
            return;
        }
        match event {
            ContainerEvent::Close => {
                if let Some(panel) = &self.side.docker {
                    panel.update(cx, |panel, cx| panel.select(None, cx));
                }
                self.show_file(false, window, cx);
            }
            ContainerEvent::Action(action) => self.ask_docker(*action, window, cx),
            ContainerEvent::Enter(split) => {
                let log = log.read(cx);
                let (id, name) = (log.id().clone(), log.name().to_string());
                let place = match split {
                    Some(split) => Place::Split(*split, cx.entity_id()),
                    None => Place::Tab,
                };
                self.ask_enter(id, name, place, window, cx);
            }
        }
    }

    /// Stop and restart always ask; on a production server start does too,
    /// and the exact command is shown.
    fn ask_docker(&mut self, action: DockerAction, window: &mut Window, cx: &mut Context<Self>) {
        let Some(log) = &self.side.container else {
            return;
        };
        let log = log.read(cx);
        let request = DockerRequest {
            action,
            id: log.id().clone(),
            name: log.name().to_string(),
            since: self.connected_since(),
        };
        let production = self.host.environment == Environment::Production;
        if !asks(action, production) {
            return cx.emit(TabEvent::Docker(request));
        }
        let title = format!("{} {}?", verb(action), request.name);
        let about = match production {
            true => t!(
                "«{host}», это боевой сервер. Будет выполнено:",
                host = self.host.name
            ),
            false => t!("«{host}». Будет выполнено:", host = self.host.name),
        };
        let command: SharedString = action.command(&request.id).into();
        let tab = cx.entity().downgrade();
        boxfish_tools::confirm(
            title,
            boxfish_tools::command_body(
                "docker-confirm-command",
                about.into(),
                command,
                production,
            ),
            ("docker-confirm", verb(action)),
            std::rc::Rc::new(move |_, cx| {
                let request = request.clone();
                let _ = tab.update(cx, |_, cx| cx.emit(TabEvent::Docker(request)));
            }),
            window,
            cx,
        );
    }

    /// Runs what the person agreed to, on the very connection they saw.
    pub(crate) fn run_docker(&mut self, request: DockerRequest, cx: &mut Context<Self>) {
        let refused = if !self.is_live() {
            Some(t!("терминал отключён"))
        } else if self.connected_since() != request.since {
            Some(t!("терминал за это время переподключился"))
        } else if self.moved() {
            Some(t!(
                "вкладка подключена к прежнему адресу хоста, переподключись"
            ))
        } else {
            None
        };
        let (Some(session), None) = (self.session().cloned(), refused) else {
            let why = refused.unwrap_or_else(|| t!("терминал отключён"));
            let text = t!(
                "Не выполнено для «{name}»: {why}.",
                name = request.name,
                why = why
            );
            return self.tell_about(&request, text, cx);
        };
        if let Some(log) = self.container_of(&request.id, cx) {
            if log.read(cx).busy().is_some() {
                return;
            }
            log.update(cx, |log, cx| log.begin(request.action, cx));
        }
        let running = session.container_action(request.action, &request.id);
        cx.spawn(async move |this, cx| {
            let result = running.await;
            let _ = this.update(cx, |this, cx| {
                let failed = match result {
                    Ok(Ok(())) => None,
                    Ok(Err(DockerError::Failed(words))) => Some(words),
                    Ok(Err(DockerError::NotInstalled)) => Some(t!("Docker не найден").into()),
                    Ok(Err(DockerError::Denied)) => Some(t!("Нет прав на Docker").into()),
                    Ok(Err(DockerError::Down)) => Some(t!("Docker не запущен").into()),
                    Err(error) => Some(crate::app::capitalized(&error.to_string())),
                };
                if let Some(log) = this.container_of(&request.id, cx) {
                    log.update(cx, |log, cx| log.finish(cx));
                }
                if let Some(words) = failed {
                    let what = match request.action {
                        DockerAction::Start => t!("Не удалось запустить «{}»", request.name),
                        DockerAction::Stop => t!("Не удалось остановить «{}»", request.name),
                        DockerAction::Restart => {
                            t!("Не удалось перезапустить «{}»", request.name)
                        }
                    };
                    this.tell_about(&request, format!("{what}: {words}"), cx);
                }
                if let Some(panel) = &this.side.docker {
                    panel.update(cx, |panel, _| panel.look_again());
                }
            });
        })
        .detach();
    }

    fn container_of(&self, id: &ContainerId, cx: &App) -> Option<Entity<ContainerLog>> {
        let log = self.side.container.as_ref()?;
        (log.read(cx).id() == id).then(|| log.clone())
    }

    /// In the log of that container when it is still open.
    fn tell_about(&mut self, request: &DockerRequest, text: String, cx: &mut Context<Self>) {
        match self.container_of(&request.id, cx) {
            Some(log) => log.update(cx, |log, cx| log.tell(text.into(), cx)),
            None => cx.emit(TabEvent::Problem(text)),
        }
    }
}

/// Looks at the server again and again while the containers are on the screen,
/// never two questions at once. A log that waits for its container keeps the
/// list coming while the window is not on the screen.
fn look(panel: Entity<DockerPanel>, window: &mut Window, cx: &mut Context<SessionTab>) -> Task<()> {
    cx.spawn_in(window, async move |this, cx| {
        let mut was_visible = true;
        loop {
            let Ok(wanted) = this.update_in(cx, |this, window, cx| {
                // Not so when the window is hidden, minimized or covered.
                let visible = window.is_visible();
                let back = visible && !std::mem::replace(&mut was_visible, visible);
                let watched = this.watches_docker() && (visible || this.log_waits(cx));
                let now = cx.background_executor().now();
                panel.update(cx, |panel, _| {
                    // Back on the screen it looks at once.
                    if !watched || back {
                        panel.due = None;
                    }
                    let due = panel.due.is_none_or(|due| now >= due);
                    let session = panel.session.clone().filter(|_| watched && due)?;
                    // What asks to look again meanwhile sets it back.
                    panel.due = Some(now + LONGEST);
                    Some((session, panel.epoch, now))
                })
            }) else {
                return;
            };
            if let Some((session, epoch, started)) = wanted {
                let found = session.containers().await;
                let running = matches!(&found, Ok(Ok(list))
                    if list.iter().any(|c| c.state == ContainerState::Running));
                let mut asked_again = false;
                let fresh = panel.update(cx, |panel, cx| {
                    if panel.epoch != epoch {
                        return false;
                    }
                    asked_again = panel.due.is_none();
                    panel.take_list(found, cx);
                    true
                });
                // Nobody sees the numbers of a window that is not on the screen.
                let visible = this.update_in(cx, |_, window, _| window.is_visible());
                // The list is shown before the slow numbers come.
                if fresh
                    && running
                    && matches!(visible, Ok(true))
                    && let Ok(Ok(usage)) = session.container_usage().await
                {
                    panel.update(cx, |panel, cx| {
                        if panel.epoch == epoch {
                            panel.take_usage(usage, cx);
                        }
                    });
                }
                let now = cx.background_executor().now();
                panel.update(cx, |panel, _| {
                    if panel.epoch == epoch && panel.due.is_some() && !asked_again {
                        let took = now.saturating_duration_since(started);
                        panel.due = Some(now + pause(took, panel.failures));
                    } else {
                        panel.due = None;
                    }
                });
            }
            cx.background_executor().timer(TICK).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{Duration, asks, pause, verb};
    use boxfish_core::ssh::DockerAction::*;

    #[test]
    fn only_a_start_on_an_ordinary_server_goes_without_a_question() {
        for (action, production, wanted) in [
            (Start, false, false),
            (Stop, false, true),
            (Restart, false, true),
            (Start, true, true),
            (Stop, true, true),
            (Restart, true, true),
        ] {
            assert_eq!(asks(action, production), wanted, "{action:?} {production}");
        }
    }

    #[test]
    fn a_slow_or_failing_server_is_asked_less_often() {
        let s = Duration::from_secs;
        assert_eq!(pause(s(0), 0), s(5));
        assert_eq!(pause(s(4), 0), s(16));
        assert_eq!(pause(s(100), 0), s(60));
        assert_eq!(pause(s(0), 1), s(10));
        assert_eq!(pause(s(0), 3), s(40));
        assert_eq!(pause(s(0), 30), s(60));
    }

    // The log pane already has a "Остановить" that other languages call a pause.
    #[test]
    fn stopping_a_container_is_not_called_a_pause() {
        let _here = boxfish_lang::Here::new(boxfish_lang::Language::English);
        assert_eq!(verb(Stop), "Stop");
    }
}
