//! The log of one container, shown in place of the terminal: its last lines
//! and what comes after, with a search and the actions on the container.

use crate::ask::open_ask;
use crate::docker::DockerPanel;
use crate::grid::Split;
use crate::logs::{Level, level};
use crate::session::{TabLook, search_bar};
use boxfish_core::ssh::{
    Container, ContainerId, ContainerLine, ContainerState, DockerAction, FollowEvent, LogReader,
};
use boxfish_terminal::{
    CursorShape, NamedColor, SearchStatus, TerminalConfig, TerminalEvent, TerminalOptions,
    TerminalView,
};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _, DropdownButton},
        h_flex,
        input::{InputEvent, InputState},
        menu::PopupMenuItem,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::time::Duration;

/// How Docker says that there is no container to read.
const NO_SUCH: &str = "No such container";
/// Rows that are kept; older ones go.
pub const ROWS: usize = 5_000;
/// Output waiting for the screen above which the log is not read further.
const HIGH_WATER: usize = 512 * 1024;
/// The most that is taken before the window gets its turn.
const BATCH: usize = 256 * 1024;

/// Where the reading of the log stands.
#[derive(Clone, Debug, PartialEq)]
enum Stream {
    Connecting,
    Following,
    /// Docker ended it: the container does not run.
    Ended,
    Lost,
    Gone,
    Failed(SharedString),
}

pub enum ContainerEvent {
    Close,
    Action(DockerAction),
    /// A shell in the container: in a tab of its own, or beside this one.
    Enter(Option<Split>),
}

pub struct ContainerLog {
    panel: Entity<DockerPanel>,
    /// As it was last seen in the list.
    container: Container,
    view: Entity<TerminalView>,
    search: Entity<InputState>,
    search_open: bool,
    found: SearchStatus,
    reader: LogReader,
    /// Lines written to the screen.
    written: usize,
    /// Lines that came while the person looked at older ones.
    unseen: usize,
    /// The next lines come after a break.
    broken: Option<&'static str>,
    stream: Stream,
    /// The connection the reading belongs to.
    epoch: u64,
    busy: Option<DockerAction>,
    /// What went wrong with an action.
    error: Option<SharedString>,
    /// Whether the grid has room on the right and below.
    room: (bool, bool),
    /// The bar over the log is too narrow for words on its buttons.
    compact: bool,
    reading: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ContainerEvent> for ContainerLog {}

impl Focusable for ContainerLog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.view.focus_handle(cx)
    }
}

fn options() -> TerminalOptions {
    TerminalOptions {
        cursor: CursorShape::Hidden,
        scrollback: ROWS,
        ..TerminalOptions::default()
    }
}

/// The time of a line as the clock here shows it.
fn clock(stamp: &str) -> Option<String> {
    let at: jiff::Timestamp = stamp.parse().ok()?;
    let local = at.to_zoned_datetime(jiff::tz::TimeZone::system());
    Some(local.strftime("%H:%M:%S").to_string())
}

/// What the lines add to the screen, after `written` of them.
fn render_lines(lines: &[ContainerLine], written: usize, out: &mut String) {
    for (at, line) in lines.iter().enumerate() {
        if written + at > 0 {
            out.push_str("\r\n");
        }
        if let Some(time) = line.stamp.as_deref().and_then(clock) {
            out.push_str("\x1b[2m");
            out.push_str(&time);
            out.push_str("\x1b[0m ");
        }
        out.push_str(match level(&line.text) {
            Level::Plain => "",
            Level::Warning => "\x1b[33m",
            Level::Error => "\x1b[31m",
        });
        out.push_str(&line.text);
        out.push_str("\x1b[0m");
    }
}

impl ContainerLog {
    pub fn new(
        panel: Entity<DockerPanel>,
        container: Container,
        config: TerminalConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut theme = config.theme.clone();
        // In some themes the yellow of the terminal is another colour.
        theme.ansi[3] = cx.theme().yellow.into();
        let config = TerminalConfig {
            options: options(),
            theme,
            ..config
        };
        let view = cx.new(|cx| TerminalView::new(config, window, cx));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Найти в логах")));
        let subscriptions = vec![
            cx.subscribe(&view, |_, _, event: &TerminalEvent, cx| {
                // Nothing typed here goes anywhere.
                if let TerminalEvent::OpenUrl(url) = event {
                    cx.open_url(url);
                }
            }),
            cx.observe(&view, |this, _, cx| {
                if this.unseen > 0 && this.at_end(cx) {
                    this.unseen = 0;
                }
                cx.notify();
            }),
            cx.observe(&panel, |this, _, cx| this.panel_changed(cx)),
            cx.subscribe_in(
                &search,
                window,
                |this, input, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => {
                        let query = input.read(cx).value();
                        this.found = this.view.update(cx, |view, cx| view.set_search(&query, cx));
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.search_step(true, cx),
                    _ => {}
                },
            ),
        ];
        let epoch = panel.read(cx).epoch();
        let mut this = Self {
            panel,
            container,
            view,
            search,
            search_open: false,
            found: SearchStatus::default(),
            reader: LogReader::default(),
            written: 0,
            unseen: 0,
            broken: None,
            stream: Stream::Connecting,
            epoch,
            busy: None,
            error: None,
            compact: false,
            room: (true, true),
            reading: None,
            _subscriptions: subscriptions,
        };
        this.read(cx);
        this
    }

    pub fn set_room(&mut self, right: bool, down: bool, cx: &mut Context<Self>) {
        self.room = (right, down);
        cx.notify();
    }

    pub fn id(&self) -> &ContainerId {
        &self.container.id
    }

    pub fn name(&self) -> &str {
        &self.container.name
    }

    pub fn busy(&self) -> Option<DockerAction> {
        self.busy
    }

    /// Docker ended the reading; it goes on once the list says the container
    /// runs.
    pub fn waits(&self) -> bool {
        self.stream == Stream::Ended
    }

    pub fn begin(&mut self, action: DockerAction, cx: &mut Context<Self>) {
        self.busy = Some(action);
        self.error = None;
        cx.notify();
    }

    pub fn finish(&mut self, cx: &mut Context<Self>) {
        self.busy = None;
        cx.notify();
    }

    pub fn tell(&mut self, text: SharedString, cx: &mut Context<Self>) {
        self.error = Some(text);
        cx.notify();
    }

    #[cfg(test)]
    pub fn view(&self) -> &Entity<TerminalView> {
        &self.view
    }

    #[cfg(test)]
    pub fn screen(&self, cx: &App) -> String {
        self.view.read(cx).screen_text()
    }

    #[cfg(test)]
    pub fn unseen(&self) -> usize {
        self.unseen
    }

    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |input, cx| {
            input.set_placeholder(t!("Найти в логах"), window, cx)
        });
        cx.notify();
    }

    /// Follows the theme and the font of the terminal.
    pub fn set_look(&mut self, look: &TabLook, cx: &mut Context<Self>) {
        let mut theme = look.theme.clone();
        theme.ansi[3] = cx.theme().yellow.into();
        self.view.update(cx, |view, cx| {
            view.set_theme(theme, cx);
            view.set_font_family(look.font.clone(), cx);
            view.set_font_size(look.font_size, cx);
        });
    }

    fn at_end(&self, cx: &App) -> bool {
        self.view
            .read(cx)
            .with_terminal(|terminal| terminal.display_offset() == 0)
    }

    fn panel_changed(&mut self, cx: &mut Context<Self>) {
        let panel = self.panel.read(cx);
        if let Some(Some(container)) = panel.container(&self.container.id) {
            self.container = container.clone();
        }
        let epoch = panel.epoch();
        if epoch != self.epoch {
            self.epoch = epoch;
            self.busy = None;
            if self.written > 0 {
                self.broken = Some(t!("дальше после перерыва в связи"));
            }
            self.read(cx);
        }
        cx.notify();
    }

    /// Reads the log on the connection the panel has now.
    fn read(&mut self, cx: &mut Context<Self>) {
        self.reading = None;
        let Some(session) = self.panel.read(cx).session().cloned() else {
            self.stream = Stream::Lost;
            return cx.notify();
        };
        self.stream = Stream::Connecting;
        let id = self.container.id.clone();
        let writer = self.view.read(cx).writer();
        self.reading = Some(cx.spawn(async move |this, cx| {
            // Between readings that gave nothing.
            let mut pause = Duration::from_secs(1);
            loop {
                let Ok(since) = this.update(cx, |this, _| this.reader.resume()) else {
                    return;
                };
                let follow = session.follow_container(&id, since.as_deref()).await;
                let mut follow = match follow {
                    Ok(follow) => follow,
                    Err(error) => {
                        let text = crate::app::capitalized(&error.to_string());
                        let _ = this.update(cx, |this, cx| {
                            this.stream = match session.is_alive() {
                                true => Stream::Failed(text.into()),
                                false => Stream::Lost,
                            };
                            cx.notify();
                        });
                        return;
                    }
                };
                if this
                    .update(cx, |this, cx| {
                        this.stream = Stream::Following;
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                let before = this.update(cx, |this, _| this.written).unwrap_or(0);
                // Docker's own words come without a time.
                let mut said = String::new();
                let mut end = None;
                while end.is_none() {
                    let Some(first) = follow.events.recv().await else {
                        end = Some((None, true));
                        break;
                    };
                    let mut next = Some(first);
                    let mut lines = Vec::new();
                    let mut taken = 0;
                    let Ok(()) = this.update(cx, |this, _| {
                        while let Some(event) = next.take() {
                            match event {
                                FollowEvent::Data(data) => {
                                    taken += data.len();
                                    lines.extend(this.reader.push(&data));
                                }
                                FollowEvent::End { code, lost } => {
                                    lines.extend(this.reader.finish());
                                    end = Some((code, lost.is_some()));
                                }
                            }
                            if taken < BATCH && end.is_none() {
                                next = follow.events.try_recv();
                            }
                        }
                    }) else {
                        return;
                    };
                    for line in lines.iter().filter(|line| line.stamp.is_none()) {
                        said = line.text.clone();
                    }
                    // That the container is gone is said below, in our words.
                    lines.retain(|line| line.stamp.is_some() || !line.text.contains(NO_SUCH));
                    if this.update(cx, |this, cx| this.take(lines, cx)).is_err() {
                        return;
                    }
                    while writer.pending_bytes() > HIGH_WATER {
                        cx.background_executor()
                            .timer(Duration::from_millis(4))
                            .await;
                    }
                    // The window gets its turn between pieces of a flood.
                    if taken >= CHUNKY {
                        cx.background_executor()
                            .timer(Duration::from_millis(30))
                            .await;
                    }
                }
                let (code, lost) = end.unwrap_or((None, true));
                drop(follow);
                let stopped = match () {
                    _ if lost => Some(Stream::Lost),
                    _ if said.contains(NO_SUCH) => Some(Stream::Gone),
                    _ if code != Some(0) => Some(Stream::Failed(match said.is_empty() {
                        true => t!("Чтение лога прервалось").into(),
                        false => said.into(),
                    })),
                    _ => None,
                };
                let Ok(fresh) = this.update(cx, |this, cx| {
                    this.stream = stopped.clone().unwrap_or(Stream::Ended);
                    if this.written > 0 {
                        this.broken = Some(match lost {
                            true => t!("дальше после перерыва в связи"),
                            false => t!("дальше после остановки"),
                        });
                    }
                    cx.notify();
                    this.written > before
                }) else {
                    return;
                };
                if stopped.is_some() {
                    return;
                }
                pause = match fresh {
                    true => Duration::from_secs(1),
                    false => (pause * 2).min(Duration::from_secs(10)),
                };
                // Reads on once the list says it may give more.
                loop {
                    cx.background_executor().timer(pause).await;
                    let Ok(found) = this.update(cx, |this, cx| {
                        let found = this.panel.read(cx).container(&this.container.id);
                        found.map(|found| found.map(|container| container.state))
                    }) else {
                        return;
                    };
                    match found {
                        Some(None) => {
                            let _ = this.update(cx, |this, cx| {
                                this.stream = Stream::Gone;
                                cx.notify();
                            });
                            return;
                        }
                        Some(Some(ContainerState::Running | ContainerState::Restarting)) => break,
                        _ => {}
                    }
                }
            }
        }));
    }

    fn take(&mut self, lines: Vec<ContainerLine>, cx: &mut Context<Self>) {
        if lines.is_empty() {
            return;
        }
        let mut out = String::new();
        if self.written == 0 {
            out.push_str("\x1b[?25l");
        }
        if let Some(why) = self.broken.take() {
            out.push_str(&format!("\r\n\x1b[2m── {why} ──\x1b[0m"));
        }
        render_lines(&lines, self.written, &mut out);
        self.written += lines.len();
        if !self.at_end(cx) {
            self.unseen += lines.len();
        }
        self.view.read(cx).write(out.as_bytes());
        cx.notify();
    }

    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = true;
        self.search.update(cx, |input, cx| input.focus(window, cx));
        let query = self.search.read(cx).value();
        self.found = self.view.update(cx, |view, cx| view.set_search(&query, cx));
        cx.notify();
    }

    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = false;
        self.view.update(cx, |view, cx| view.clear_search(cx));
        window.focus(&self.view.focus_handle(cx), cx);
        cx.notify();
    }

    fn search_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.found = self.view.update(cx, |view, cx| {
            if forward {
                view.search_next(cx);
            } else {
                view.search_prev(cx);
            }
            view.search_status()
        });
        cx.notify();
    }

    fn header(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let panel = self.panel.read(cx);
        let gone = self.stream == Stream::Gone
            || matches!(panel.container(&self.container.id), Some(None));
        let state = match () {
            _ if gone => t!("удалён").to_string(),
            _ => self.container.state_text(),
        };
        let ready = panel.session().is_some() && self.busy.is_none();
        let actions: &[(DockerAction, &str, &'static str)] = match () {
            _ if gone => &[],
            _ if self.container.state.is_stopped() => {
                &[(DockerAction::Start, "docker-start", mark!("Запустить"))]
            }
            _ => &[
                (
                    DockerAction::Restart,
                    "docker-restart",
                    mark!("Перезапустить"),
                ),
                (
                    DockerAction::Stop,
                    "docker-stop",
                    mark!("Остановить##docker"),
                ),
            ],
        };
        let compact = self.compact;
        let this = cx.entity().downgrade();
        // Known only once the bar is laid out.
        let measure = canvas(
            move |bounds, window, cx| {
                let narrow = bounds.size.width < HEADER_WORDS;
                if narrow != compact {
                    window.defer(cx, move |_, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.compact = narrow;
                            cx.notify();
                        });
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let busy = self.busy.map(|action| match action {
            DockerAction::Start => t!("Запускаю…"),
            DockerAction::Stop => t!("Останавливаю…"),
            DockerAction::Restart => t!("Перезапускаю…"),
        });
        h_flex()
            .flex_none()
            .h(px(38.))
            .w_full()
            .pl(px(12.))
            .pr(px(6.))
            // A tile of the grid beside the list is very narrow.
            .gap(px(if compact { 2. } else { 8. }))
            .whitespace_nowrap()
            .border_b_1()
            .border_color(theme.border)
            .relative()
            .child(measure)
            .child(
                div()
                    .id("container-name")
                    .test_support()
                    .aria_label(self.container.name.clone())
                    .min_w(px(if compact { 24. } else { 48. }))
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.container.name.clone()),
            )
            .child(
                div()
                    .id("container-state")
                    .test_support()
                    .aria_label(state.clone())
                    .min_w_0()
                    .truncate()
                    .text_color(theme.muted_foreground)
                    .child(busy.map_or(state, str::to_string)),
            )
            .child(div().flex_1())
            .children(
                (!gone && self.container.state == ContainerState::Running)
                    .then(|| self.terminal_button(ready, cx)),
            )
            .children(actions.iter().map(|(action, id, label)| {
                let action = *action;
                let words = boxfish_lang::get(label);
                let button = Button::new(*id).ghost().small().flex_none();
                match compact {
                    true => button
                        .icon(Icon::new(match action {
                            DockerAction::Start => IconName::Play,
                            DockerAction::Stop => IconName::Square,
                            DockerAction::Restart => IconName::RefreshCw,
                        }))
                        .tooltip(words)
                        .accessibility_label(words),
                    false => button.label(words),
                }
                .disabled(!ready)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(ContainerEvent::Action(action))))
            }))
            .child(
                Button::new("container-close")
                    .ghost()
                    .small()
                    .flex_none()
                    .icon(Icon::new(IconName::X))
                    .tooltip(t!("Вернуться в терминал"))
                    .accessibility_label(t!("Вернуться в терминал"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ContainerEvent::Close))),
            )
    }

    /// «Терминал», with the places it can open in under the arrow.
    fn terminal_button(&self, ready: bool, cx: &Context<Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let (right, down) = self.room;
        DropdownButton::new("container-shell")
            .flex_none()
            .small()
            .primary()
            .disabled(!ready)
            .button(
                Button::new("container-terminal")
                    .map(|button| match self.compact {
                        true => button
                            .icon(Icon::new(IconName::SquareTerminal))
                            .tooltip(t!("Терминал"))
                            .accessibility_label(t!("Терминал")),
                        false => button.label(t!("Терминал")),
                    })
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(ContainerEvent::Enter(None)))),
            )
            .menu_accessibility_label(t!("Где открыть терминал"))
            .dropdown_menu(move |menu, _, _| {
                let item = |label: &'static str, split: Option<Split>, room: bool| {
                    let this = this.clone();
                    PopupMenuItem::new(label)
                        .disabled(!room)
                        .on_click(move |_, _, cx| {
                            let _ = this.update(cx, |_, cx| cx.emit(ContainerEvent::Enter(split)));
                        })
                };
                menu.item(item(t!("Открыть во вкладке"), None, true))
                    .item(item(t!("Открыть справа"), Some(Split::Right), right))
                    .item(item(t!("Открыть снизу"), Some(Split::Down), down))
            })
    }

    /// The colour of the dot and what is going on.
    fn status(&self, cx: &App) -> (Hsla, SharedString) {
        let theme = cx.theme();
        match &self.stream {
            Stream::Connecting => (theme.muted_foreground, t!("Загрузка…").into()),
            Stream::Following => (theme.success, t!("Новые строки появляются сами").into()),
            Stream::Ended if self.container.state.is_stopped() => (
                theme.muted_foreground,
                t!("Контейнер не работает, новых строк нет").into(),
            ),
            Stream::Ended => (theme.yellow, t!("Жду новых строк от контейнера").into()),
            Stream::Lost => (theme.yellow, t!("Нет связи с сервером").into()),
            Stream::Gone => (
                theme.yellow,
                t!("Контейнера больше нет. Выбери другой в списке.").into(),
            ),
            Stream::Failed(text) => (theme.danger, text.clone()),
        }
    }

    /// The tint and the edge of the lines with errors, the edge of warnings.
    fn marks(&self, cx: &App) -> Vec<AnyElement> {
        let theme = cx.theme();
        let view = self.view.read(cx);
        let mark = |(top, height), color: Hsla, tint: f32| {
            div()
                .absolute()
                .left(px(3.))
                .right(px(12.))
                .top(top)
                .h(height)
                .border_l_2()
                .border_color(color)
                .bg(color.opacity(tint))
                .into_any_element()
        };
        let errors = view.colored_lines(NamedColor::Red).into_iter();
        let warnings = view.colored_lines(NamedColor::Yellow).into_iter();
        errors
            .map(|line| mark(line, theme.danger, 0.13))
            .chain(warnings.map(|line| mark(line, theme.yellow, 0.)))
            .collect()
    }

    /// What can be done with the selected lines, right beside them.
    fn selection_bar(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let bar = size(px(238.), px(36.));
        let at = self.view.read(cx).beside_selection(bar)?;
        let theme = cx.theme();
        let bar = h_flex()
            .id("docker-selection")
            .test_support()
            .occlude()
            .absolute()
            .left(at.x)
            .top(at.y)
            .h(bar.height)
            .px(px(5.))
            .gap(px(5.))
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_md()
            .child(
                Button::new("docker-copy")
                    .small()
                    .label(t!("Копировать"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.view.update(cx, |view, cx| {
                            view.copy(cx);
                            view.clear_selection(cx);
                        });
                    })),
            )
            .child(
                Button::new("docker-ask")
                    .small()
                    .primary()
                    .label(t!("Спросить агента"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        let view = this.view.read(cx);
                        let focus = view.focus_handle(cx);
                        if let Some(text) = view.selection_text() {
                            open_ask(&text, focus, window, cx);
                        }
                    })),
            );
        Some(bar.into_any_element())
    }
}

/// Under this width the buttons over the log are icons.
const HEADER_WORDS: Pixels = px(460.);

/// A piece this big is a flood: the window is let in before the next.
const CHUNKY: usize = 32 * 1024;

impl Render for ContainerLog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let background: Hsla = self.view.read(cx).theme().background.into();
        let theme = cx.theme();
        let more = (self.unseen > 0).then(|| {
            let label = t!("Новых строк: {}", self.unseen);
            h_flex()
                .absolute()
                .bottom(px(10.))
                .left_0()
                .right_0()
                .justify_center()
                .child(
                    Button::new("docker-unseen")
                        .small()
                        .primary()
                        .icon(Icon::new(IconName::ArrowDown))
                        .label(label)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.view.update(cx, |view, cx| view.scroll_to_bottom(cx));
                        })),
                )
        });
        let nothing = (self.written == 0 && self.stream != Stream::Connecting)
            .then(|| t!("В логе пока ничего нет"));
        let (color, status) = self.status(cx);
        let search = self.search_open.then(|| {
            search_bar(
                &self.search,
                self.found,
                t!("Найти в логах"),
                Self::search_step,
                Self::close_search,
                cx,
            )
        });
        v_flex()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .bg(theme.background)
            .text_color(theme.foreground)
            .text_size(px(13.))
            .child(self.header(cx))
            .children(self.error.clone().map(|text| {
                h_flex()
                    .id("docker-action-error")
                    .test_support()
                    .aria_label(text.clone())
                    .flex_none()
                    .items_start()
                    .gap_2()
                    .px(px(12.))
                    .py(px(6.))
                    .border_b_1()
                    .border_color(theme.border)
                    .bg(theme.sidebar)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_color(theme.danger)
                            .child(text),
                    )
                    .child(
                        Button::new("docker-error-close")
                            .ghost()
                            .xsmall()
                            .flex_none()
                            .icon(Icon::new(IconName::X))
                            .accessibility_label(t!("Закрыть"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.error = None;
                                cx.notify();
                            })),
                    )
            }))
            .child(
                div()
                    .id("docker-log-text")
                    .test_support()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .bg(background)
                    .child(self.view.clone())
                    .children(self.marks(cx))
                    .children(nothing.map(|text| {
                        h_flex()
                            .absolute()
                            .size_full()
                            .top_0()
                            .left_0()
                            .justify_center()
                            .text_color(theme.muted_foreground)
                            .child(text)
                    }))
                    .children(more)
                    .children(self.selection_bar(cx))
                    .children(search),
            )
            .child(
                h_flex()
                    .flex_none()
                    .h(px(26.))
                    .px_3()
                    .gap_2()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .border_t_1()
                    .border_color(theme.border)
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child(div().flex_none().size(px(8.)).rounded_full().bg(color))
                    .child(
                        div()
                            .id("docker-status")
                            .test_support()
                            .aria_label(status.clone())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(status),
                    ),
            )
    }
}
