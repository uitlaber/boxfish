//! The end of a file on a server and what is added to it, shown in place of
//! the terminal. The file is never downloaded whole.

use crate::ask::open_ask;
use crate::session::TabLook;
use boxfish_core::ssh::{FilePart, Sftp, SshError};
use boxfish_files::paths::size_text;
use boxfish_terminal::{
    CursorShape, NamedColor, TerminalConfig, TerminalEvent, TerminalOptions, TerminalTheme,
    TerminalView,
};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        tooltip::Tooltip,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::collections::VecDeque;
use std::time::Duration;

/// Lines that are kept.
const LINES: usize = 10_000;
/// Rows of the view: long lines take several.
const ROWS: usize = 20_000;
/// The most that is read at once.
const PIECE: u64 = 2 * 1024 * 1024;
const PAUSE: Duration = Duration::from_secs(1);
/// The pause while the file cannot be read.
const LONG_PAUSE: Duration = Duration::from_secs(5);
/// Longer lines are cut.
const LINE_CHARS: usize = 4_000;
const TAB: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Plain,
    Warning,
    Error,
}

/// What the line says about itself: the first word that names a level.
pub(crate) fn level(line: &str) -> Level {
    let bytes = line.as_bytes();
    let mut at = 0usize;
    for word in line.split(|c: char| !c.is_alphanumeric()) {
        let before = at.checked_sub(1).map(|at| bytes[at]);
        at += word.len();
        at += line[at..].chars().next().map_or(0, char::len_utf8);
        if word.len() < 3 {
            continue;
        }
        // `TypeError`, `NullPointerException`.
        if word.ends_with("Error") || word.ends_with("Exception") {
            return Level::Error;
        }
        match word.to_ascii_lowercase().as_str() {
            "error" | "err" | "fatal" | "critical" | "crit" | "emerg" | "emergency" | "alert"
            | "panic" | "severe" | "exception" => return Level::Error,
            "warn" | "warning" => return Level::Warning,
            // `INFO`, `[info]`, `level=info`; elsewhere it is just a word.
            "info" | "debug" | "trace" | "notice"
                if word.bytes().all(|b| b.is_ascii_uppercase())
                    || matches!(before, Some(b'=' | b'[' | b'"' | b'<' | b'(')) =>
            {
                return Level::Plain;
            }
            _ => {}
        }
    }
    Level::Plain
}

/// The text of a line without anything a terminal would obey. What is added to
/// the line later never changes the text it had.
fn clean(line: &[u8]) -> String {
    let line = match std::str::from_utf8(line) {
        // The rest of the last character has not come yet.
        Err(error) if error.error_len().is_none() => &line[..error.valid_up_to()],
        _ => line,
    };
    let line = String::from_utf8_lossy(line);
    let line = line.strip_suffix('\r').unwrap_or(&line);
    let mut text = String::with_capacity(line.len());
    let mut count = 0;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if count >= LINE_CHARS {
            text.push('…');
            break;
        }
        match c {
            '\t' => {
                let wide = TAB - count % TAB;
                text.extend(std::iter::repeat_n(' ', wide));
                count += wide;
            }
            // Colours: `ESC [ … letter`.
            '\u{1b}' if chars.peek() == Some(&'[') => {
                chars.next();
                chars.find(|c| ('@'..='~').contains(c));
            }
            c if c.is_control() => {}
            c => {
                text.push(c);
                count += 1;
            }
        }
    }
    text
}

struct Line {
    text: String,
    level: Level,
}

impl Line {
    fn new(bytes: &[u8]) -> Self {
        let text = clean(bytes);
        let level = level(&text);
        Self { text, level }
    }
}

/// Which lines are shown.
#[derive(Default, PartialEq, Eq)]
struct Filter {
    /// In lower case.
    word: String,
    errors: bool,
}

impl Filter {
    fn any(&self) -> bool {
        self.errors || !self.word.is_empty()
    }

    fn fits(&self, line: &Line) -> bool {
        (!self.errors || line.level == Level::Error)
            && (self.word.is_empty() || line.text.to_lowercase().contains(&self.word))
    }
}

/// The lines that were read, and what of them went to the screen.
#[derive(Default)]
struct Lines {
    lines: VecDeque<Line>,
    /// The last line while its end has not come.
    open: Vec<u8>,
    /// How much of the text of the open line is on the screen.
    open_shown: Option<usize>,
    /// The file has lines before these.
    cut: bool,
    filter: Filter,
    /// Lines on the screen.
    shown: usize,
}

impl Lines {
    fn put(&mut self, line: &Line, from: usize, out: &mut String) {
        if from == 0 {
            if self.shown > 0 {
                out.push_str("\r\n");
            }
            self.shown += 1;
        }
        out.push_str(match line.level {
            Level::Plain => "",
            Level::Warning => "\x1b[33m",
            Level::Error => "\x1b[31m",
        });
        out.push_str(line.text.get(from..).unwrap_or_default());
        out.push_str("\x1b[0m");
    }

    /// Takes what was added to the file; what to write on the screen goes to
    /// `out`. Gives the number of lines that appeared there.
    fn add(&mut self, data: &[u8], out: &mut String) -> usize {
        let before = self.shown;
        let mut rest = data;
        while let Some(end) = rest.iter().position(|b| *b == b'\n') {
            self.open.extend_from_slice(&rest[..end]);
            rest = &rest[end + 1..];
            let line = Line::new(&std::mem::take(&mut self.open));
            match self.open_shown.take() {
                Some(from) => self.put(&line, from, out),
                None if self.filter.fits(&line) => self.put(&line, 0, out),
                None => {}
            }
            self.lines.push_back(line);
            if self.lines.len() > LINES {
                self.lines.pop_front();
                self.cut = true;
            }
        }
        self.open.extend_from_slice(rest);
        // A program that never ends its line must not fill the memory.
        self.open.truncate(LINE_CHARS * 4 + 4);
        self.shown - before
    }

    /// Nothing more came for a while: shows the last line as it is.
    fn settle(&mut self, out: &mut String) -> usize {
        let before = self.shown;
        if !self.open.is_empty() {
            let line = Line::new(&self.open);
            let from = self.open_shown.unwrap_or(0);
            let known = self.open_shown.is_some();
            if (known && line.text.len() > from)
                || (!known && !line.text.is_empty() && self.filter.fits(&line))
            {
                self.open_shown = Some(line.text.len());
                self.put(&line, from, out);
            }
        }
        self.shown - before
    }

    /// The whole screen anew.
    fn draw(&mut self) -> String {
        let mut out = String::from("\x1bc\x1b[?25l");
        self.shown = 0;
        self.open_shown = None;
        let lines = std::mem::take(&mut self.lines);
        for line in &lines {
            if self.filter.fits(line) {
                self.put(line, 0, &mut out);
            }
        }
        self.lines = lines;
        self.settle(&mut out);
        out
    }

    fn total(&self) -> usize {
        self.lines.len() + usize::from(!self.open.is_empty())
    }
}

/// 10000 → "10 000".
fn thousands(number: usize) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            text.push('\u{a0}');
        }
        text.push(digit);
    }
    text
}

fn lines_word(count: usize) -> &'static str {
    boxfish_lang::form(count as u64, mark!("строка|строки|строк"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum State {
    Loading,
    Fine,
    Missing,
    Failed(SharedString),
}

pub enum LogEvent {
    Close,
    ShowTerminal,
    Download,
}

pub struct LogView {
    path: String,
    /// `None` while there is no connection.
    sftp: Option<Sftp>,
    view: Entity<TerminalView>,
    word: Entity<InputState>,
    lines: Lines,
    /// Where in the file to read on.
    next: Option<u64>,
    size: Option<u64>,
    state: State,
    following: bool,
    /// Lines that came while the person looked at older ones.
    unseen: usize,
    reading: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<LogEvent> for LogView {}

impl Focusable for LogView {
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

/// In some themes the yellow of the terminal is another colour.
fn with_yellow(mut theme: TerminalTheme, cx: &App) -> TerminalTheme {
    theme.ansi[3] = cx.theme().yellow.into();
    theme
}

impl LogView {
    pub fn new(
        sftp: Option<Sftp>,
        path: String,
        config: TerminalConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let config = TerminalConfig {
            options: options(),
            theme: with_yellow(config.theme, cx),
            ..config
        };
        let view = cx.new(|cx| TerminalView::new(config, window, cx));
        let word =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("Показать строки со словом…")));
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
            cx.subscribe(&word, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let word = input.read(cx).value().trim().to_lowercase();
                    if word != this.lines.filter.word {
                        this.lines.filter.word = word;
                        this.redraw(cx);
                    }
                }
            }),
        ];
        let mut this = Self {
            path,
            sftp,
            view,
            word,
            lines: Lines::default(),
            next: None,
            size: None,
            state: State::Loading,
            following: true,
            unseen: 0,
            reading: None,
            _subscriptions: subscriptions,
        };
        this.read_on(cx);
        this
    }

    /// Texts the fields keep, in the language of now.
    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.word.update(cx, |input, cx| {
            input.set_placeholder(t!("Показать строки со словом…"), window, cx)
        });
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    #[cfg(test)]
    pub fn view(&self) -> &Entity<TerminalView> {
        &self.view
    }

    /// Follows the theme and the font of the terminal.
    pub fn set_look(&mut self, look: &TabLook, cx: &mut Context<Self>) {
        let theme = with_yellow(look.theme.clone(), cx);
        self.view.update(cx, |view, cx| {
            view.set_theme(theme, cx);
            view.set_font_family(look.font.clone(), cx);
            view.set_font_size(look.font_size, cx);
        });
    }

    #[cfg(test)]
    pub fn screen(&self, cx: &App) -> String {
        self.view.read(cx).screen_text()
    }

    #[cfg(test)]
    pub fn unseen(&self) -> usize {
        self.unseen
    }

    /// `None` when the connection is lost; reading goes on with the next one
    /// from where it stopped.
    pub fn set_sftp(&mut self, sftp: Option<Sftp>, cx: &mut Context<Self>) {
        self.sftp = sftp;
        self.read_on(cx);
        cx.notify();
    }

    pub fn focus_word(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.word.update(cx, |input, cx| input.focus(window, cx));
    }

    fn at_end(&self, cx: &App) -> bool {
        self.view
            .read(cx)
            .with_terminal(|terminal| terminal.display_offset() == 0)
    }

    /// Reads the file again and again while it is followed.
    fn read_on(&mut self, cx: &mut Context<Self>) {
        self.reading = None;
        let Some(sftp) = self.sftp.clone().filter(|_| self.following) else {
            return;
        };
        self.reading = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok((path, next)) = this.update(cx, |this, _| (this.path.clone(), this.next))
                else {
                    return;
                };
                let part = sftp.read_tail(path, next, PIECE).await;
                let Ok(pause) = this.update(cx, |this, cx| this.take(part, cx)) else {
                    return;
                };
                cx.background_executor().timer(pause).await;
            }
        }));
    }

    fn take(&mut self, part: Result<FilePart, SshError>, cx: &mut Context<Self>) -> Duration {
        let before = (self.state.clone(), self.size);
        let mut pause = PAUSE;
        match part {
            Ok(part) => {
                self.state = State::Fine;
                self.size = Some(part.size);
                self.show(part, cx);
            }
            Err(SshError::NotFound(_)) => self.state = State::Missing,
            // The tab is about to tell of the loss.
            Err(SshError::Disconnected(_)) => pause = LONG_PAUSE,
            Err(SshError::PermissionDenied(_)) => {
                self.state = State::Failed(t!("Нет прав на чтение этого файла").into());
                pause = LONG_PAUSE;
            }
            Err(error) => {
                self.state = State::Failed(crate::app::capitalized(&error.to_string()).into());
                pause = LONG_PAUSE;
            }
        }
        if before != (self.state.clone(), self.size) {
            cx.notify();
        }
        pause
    }

    fn show(&mut self, part: FilePart, cx: &mut Context<Self>) {
        let mut data = part.data.as_slice();
        let end = part.start + data.len() as u64;
        // The first reading, another file under this name, or more than one
        // piece at once.
        let anew = self.next != Some(part.start);
        self.next = Some(end);
        if anew {
            let filter = std::mem::take(&mut self.lines.filter);
            self.lines = Lines {
                filter,
                cut: part.start > 0,
                ..Lines::default()
            };
            // The piece starts in the middle of a line.
            if part.start > 0
                && let Some(end) = data.iter().position(|b| *b == b'\n')
            {
                data = &data[end + 1..];
            }
            self.lines.add(data, &mut String::new());
            return self.redraw(cx);
        }
        let mut out = String::new();
        let new = match data.is_empty() {
            true => self.lines.settle(&mut out),
            false => self.lines.add(data, &mut out),
        };
        if !self.at_end(cx) {
            self.unseen += new;
        }
        if !out.is_empty() {
            self.view.read(cx).write(out.as_bytes());
        }
        if new > 0 || !data.is_empty() {
            cx.notify();
        }
    }

    fn redraw(&mut self, cx: &mut Context<Self>) {
        self.unseen = 0;
        let text = self.lines.draw();
        self.view.read(cx).write(text.as_bytes());
        cx.notify();
    }

    fn header(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let name = self.path.rsplit('/').next().unwrap_or(&self.path);
        let tip = SharedString::from(self.path.clone());
        h_flex()
            .flex_none()
            .h(px(38.))
            .w_full()
            .pl(px(12.))
            .pr(px(6.))
            .gap_2()
            .whitespace_nowrap()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .id("log-title")
                    .test_support()
                    .aria_label(name.to_string())
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(name.to_string()),
            )
            .children(self.size.map(|size| {
                div()
                    .id("log-size")
                    .test_support()
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(theme.muted_foreground)
                    .child(size_text(size))
            }))
            .child(div().flex_1())
            .child(
                Button::new("log-download")
                    .small()
                    .flex_none()
                    .label(t!("Скачать"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(LogEvent::Download))),
            )
            .child(
                Button::new("log-terminal")
                    .small()
                    .flex_none()
                    .label(t!("К терминалу"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(LogEvent::ShowTerminal))),
            )
            .child(
                Button::new("log-close")
                    .ghost()
                    .small()
                    .flex_none()
                    .icon(Icon::new(IconName::X))
                    .tooltip(t!("Закрыть"))
                    .accessibility_label(t!("Закрыть лог"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(LogEvent::Close))),
            )
    }

    fn filters(&self, cx: &Context<Self>) -> impl IntoElement {
        let (label, icon) = match self.following {
            true => (t!("Остановить"), IconName::Pause),
            false => (t!("Продолжить"), IconName::Play),
        };
        h_flex()
            .flex_none()
            .w_full()
            .px(px(12.))
            .py(px(7.))
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.word)
                        .id("log-word")
                        .small()
                        .cleanable(true)
                        .aria_label(t!("Показать строки со словом")),
                ),
            )
            .child(
                Button::new("log-errors")
                    .small()
                    .flex_none()
                    .selected(self.lines.filter.errors)
                    .label(t!("Только ошибки"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.lines.filter.errors = !this.lines.filter.errors;
                        this.redraw(cx);
                    })),
            )
            .child(
                Button::new("log-pause")
                    .small()
                    .primary()
                    .flex_none()
                    .icon(Icon::new(icon))
                    .label(label)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.following = !this.following;
                        this.read_on(cx);
                        cx.notify();
                    })),
            )
    }

    /// The colour of the dot and what is going on.
    fn status(&self, cx: &App) -> (Hsla, SharedString) {
        let theme = cx.theme();
        match &self.state {
            _ if self.sftp.is_none() => (theme.yellow, t!("Нет связи с сервером").into()),
            _ if !self.following => (theme.muted_foreground, t!("Остановлено").into()),
            State::Loading => (theme.muted_foreground, t!("Загрузка…").into()),
            State::Fine => (theme.success, t!("Слежу за файлом").into()),
            State::Missing => (theme.yellow, t!("Файла сейчас нет").into()),
            State::Failed(text) => (theme.danger, text.clone()),
        }
    }

    fn amount(&self) -> String {
        let total = self.lines.total();
        if self.lines.filter.any() {
            let shown = thousands(self.lines.shown.min(total));
            return t!("Найдено: {} из {}", shown, thousands(total));
        }
        match self.lines.cut {
            true => t!("Последние {} {}", thousands(total), lines_word(total)),
            false => t!("Весь файл: {} {}", thousands(total), lines_word(total)),
        }
    }

    fn footer(&self, cx: &App) -> impl IntoElement {
        let (color, status) = self.status(cx);
        let theme = cx.theme();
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
                    .id("log-status")
                    .test_support()
                    .aria_label(status.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(status),
            )
            .when(self.size.is_some(), |this| {
                let amount = self.amount();
                this.child(
                    div()
                        .id("log-amount")
                        .test_support()
                        .aria_label(amount.clone())
                        .flex_none()
                        .child(amount),
                )
            })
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
            .id("log-selection")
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
                Button::new("log-copy")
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
                Button::new("log-ask")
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

    /// Why there is nothing on the screen.
    fn nothing(&self) -> Option<&'static str> {
        if self.lines.shown > 0 || self.size.is_none() {
            return None;
        }
        Some(match self.lines.total() {
            0 => t!("В файле пока ничего нет"),
            _ => t!("Таких строк нет"),
        })
    }
}

impl Render for LogView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let background: Hsla = self.view.read(cx).theme().background.into();
        let theme = cx.theme();
        let more = (self.unseen > 0).then(|| {
            let label = t!("Новых строк: {}", thousands(self.unseen));
            h_flex()
                .absolute()
                .bottom(px(10.))
                .left_0()
                .right_0()
                .justify_center()
                .child(
                    Button::new("log-unseen")
                        .small()
                        .primary()
                        .icon(Icon::new(IconName::ArrowDown))
                        .label(label)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.view.update(cx, |view, cx| view.scroll_to_bottom(cx));
                        })),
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
            .child(self.filters(cx))
            .child(
                div()
                    .id("log-text")
                    .test_support()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .bg(background)
                    .child(self.view.clone())
                    .children(self.marks(cx))
                    .children(self.nothing().map(|text| {
                        h_flex()
                            .id("log-nothing")
                            .test_support()
                            .absolute()
                            .size_full()
                            .top_0()
                            .left_0()
                            .justify_center()
                            .text_color(theme.muted_foreground)
                            .child(text)
                    }))
                    .children(more)
                    .children(self.selection_bar(cx)),
            )
            .child(self.footer(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::{LINE_CHARS, LINES, Level, Lines, clean, level, lines_word, thousands};

    #[test]
    fn levels_are_read_from_the_words() {
        use Level::*;
        for (line, wanted) in [
            ("05:29:01 INFO order 48213 paid", Plain),
            ("05:29:07 WARNING slow query 2,1 s", Warning),
            ("05:29:09 ERROR payment: connection refused", Error),
            ("[2026-01-02] production.ERROR: нет связи", Error),
            ("level=info msg=\"no error here\"", Plain),
            ("[warn] 12 workers", Warning),
            ("Uncaught TypeError: x is not a function", Error),
            ("java.lang.NullPointerException", Error),
            ("GET /errors/list 200", Plain),
            ("GET /info failed with fatal", Error),
            ("ошибок нет", Plain),
            ("", Plain),
        ] {
            assert_eq!(level(line), wanted, "{line}");
        }
    }

    #[test]
    fn a_log_cannot_command_the_terminal() {
        assert_eq!(clean(b"\x1b[31mred\x1b[0m\r"), "red");
        assert_eq!(clean(b"a\tb\x07\x08c\0"), "a       bc");
        assert_eq!(
            clean("x\u{1b}]0;title\u{7}\u{9b}2Jy".as_bytes()),
            "x]0;title2Jy"
        );
        // Windows-1251 is not readable, but it breaks nothing.
        assert_eq!(clean(b"\xcf\xf0 ok"), "\u{fffd}\u{fffd} ok");
        // Half of a letter waits for the other one.
        assert_eq!(clean(&"да".as_bytes()[..3]), "д");
        assert_eq!(clean(&[b'x'; 9000]).chars().count(), LINE_CHARS + 1);
    }

    fn add(lines: &mut Lines, data: &str) -> (usize, String) {
        let mut out = String::new();
        (lines.add(data.as_bytes(), &mut out), out)
    }

    #[test]
    fn a_line_without_its_end_waits_and_goes_on() {
        let mut lines = Lines::default();
        assert_eq!(add(&mut lines, "one\ntw"), (1, "one\x1b[0m".into()));
        let mut out = String::new();
        assert_eq!(lines.settle(&mut out), 1);
        assert_eq!(out, "\r\ntw\x1b[0m");
        assert_eq!(lines.settle(&mut out), 0);
        // What is on the screen is only added to.
        let (new, out) = add(&mut lines, "o\nERROR\n");
        assert_eq!((new, out.as_str()), (1, "o\x1b[0m\r\n\x1b[31mERROR\x1b[0m"));
        assert_eq!((lines.shown, lines.total()), (3, 3));
    }

    #[test]
    fn filters_choose_among_what_was_read() {
        let mut lines = Lines::default();
        add(&mut lines, "INFO Заказ 1\nERROR заказ 2\nERROR оплата\n");
        lines.filter.word = "заказ".into();
        assert!(!lines.draw().contains("оплата"));
        assert_eq!(lines.shown, 2);
        lines.filter.errors = true;
        let text = lines.draw();
        assert!(text.contains("заказ 2") && !text.contains("Заказ 1"));
        assert_eq!(add(&mut lines, "INFO заказ 3\nERROR заказ 4\n").0, 1);
        assert_eq!((lines.shown, lines.total()), (2, 5));
    }

    #[test]
    fn only_the_last_lines_are_kept() {
        let mut lines = Lines::default();
        let text: String = (0..LINES + 5).map(|n| format!("line {n}\n")).collect();
        add(&mut lines, &text);
        assert_eq!((lines.total(), lines.cut), (LINES, true));
        assert_eq!(lines.lines[0].text, "line 5");
        assert_eq!(thousands(LINES), "10\u{a0}000");
        assert_eq!(thousands(999), "999");
        let words = [1, 2, 5, 11, 21, 112].map(lines_word);
        assert_eq!(
            words,
            ["строка", "строки", "строк", "строк", "строка", "строк"]
        );
    }
}
