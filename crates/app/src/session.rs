//! One tab: the way to a host, then its terminal.

use crate::stats::Stats;
use crate::{
    app::{FindInTerminal, capitalized},
    ask::open_ask,
    container::{Entry, Inside},
    grid::Split,
    hotkeys::{hint, with_hint},
    side::Side,
    widgets::os_badge,
};
use boxfish_core::{
    kept::KeptKeys,
    model::{Environment, Host, HostId, OsInfo},
    secrets::{self, Secret, Store},
    ssh::{
        self, AuthPrompt, ConnectControl, ConnectEvent, ConnectOptions, HostKeyKind, HostKeyPrompt,
        Jump, JumpHost, LogLine, PtySize, Saved, SecretKind, SecretPrompt, SecretText, Session,
        SessionEvent, Shell, ShellEvent, ShellHandle, SshError, Stage,
    },
    store::FilesSort,
    text::error_text,
};
use boxfish_files::ExternalEditor;
use boxfish_terminal::{
    BlockState, CopySelection, PasteClipboard, SearchStatus, SelectAll, TerminalConfig,
    TerminalEvent, TerminalOptions, TerminalTheme, TerminalView,
};
use boxfish_tools::paste_text;
use futures::channel::oneshot;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        dialog::DialogButtonProps,
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::PopupMenu,
        scroll::ScrollableElement as _,
        spinner::Spinner,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use jiff::{Timestamp, tz::TimeZone};
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

/// Output waiting in the terminal above which the shell is not read further,
/// so a flood from the server piles up there and not in this process.
const HIGH_WATER: usize = 1024 * 1024;

/// A command that ran at least this long is worth a notification.
const LONG_COMMAND: Duration = Duration::from_secs(30);

/// How much of a container shell's first output is kept to explain a failure.
const HEAD: usize = 4096;
/// After the first output of `docker exec` it surely follows the size.
const EXEC_STARTS: Duration = Duration::from_millis(500);

/// Seconds before each next attempt to connect again; the last one repeats.
const RETRY_PAUSES: [u64; 6] = [2, 5, 10, 20, 30, 60];

/// A connection that lived this long starts the pauses over.
const STEADY: Duration = Duration::from_secs(60);

/// Undoes what a program of the old shell left on: an unfinished sequence, the
/// screen of an editor, the mouse, pastes, keys, margins, colours and tags.
const TIDY: &str = "\x18\x1b[?2026l\x1b[?1049l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\
    \x1b[?1006l\x1b[?1004l\x1b[?2004l\x1b[?1l\x1b>\x1b7\x1b[?6l\x1b[r\x1b8\x1b[?7h\x1b[4l\
    \x1b[?25h\x1b(B\x0f\x1b[0m\x1b]8;;\x1b\\";

/// The tag of such a notification, followed by the id of its tab.
pub const COMMAND_DONE: &str = "command-done-";

/// Where connections look for keys and what they may keep.
#[derive(Clone)]
pub struct ConnectEnv {
    pub known_hosts: Option<PathBuf>,
    pub ssh_dir: Option<PathBuf>,
    pub use_agent: bool,
    /// Where passwords are saved. `None` saves none. A call may wait for the
    /// person: never on the thread of the window, see [`secrets::aside`].
    pub secrets: Option<Arc<dyn Store>>,
    /// The keys Boxfish keeps itself.
    pub keys: Option<KeptKeys>,
}

impl Default for ConnectEnv {
    fn default() -> Self {
        Self {
            known_hosts: None,
            ssh_dir: None,
            use_agent: std::env::var_os("BOXFISH_SSH_AGENT").is_none_or(|value| value != "off"),
            secrets: Some(Arc::new(secrets::System)),
            keys: None,
        }
    }
}

/// How the terminal of a tab looks; follows the theme and the settings.
#[derive(Clone)]
pub struct TabLook {
    pub theme: TerminalTheme,
    pub font: SharedString,
    pub font_size: f32,
    pub options: TerminalOptions,
    /// The program files of the server are opened in.
    pub editor: Option<ExternalEditor>,
    /// The data folder, for old contents of files, and whether to keep them.
    pub versions: Option<(std::path::PathBuf, bool)>,
    /// Show how busy the server is.
    pub stats: bool,
    pub files_sort: FilesSort,
    /// Marked folders of this computer.
    pub local_favorites: Vec<String>,
    /// Tell through the system when a long command ends.
    pub notify: bool,
    /// Connect again by itself when the connection is lost.
    pub reconnect: bool,
    /// The width the person gave the pane beside the terminal.
    pub side_width: f32,
}

pub enum TabEvent {
    /// The tab strip shows something else now.
    Changed,
    Connected(Option<OsInfo>),
    /// A container re-entry authenticated a new SSH connection.
    #[cfg(target_os = "macos")]
    Reauthenticated,
    /// What the person asked to remember is saved, or was refused.
    Remembered,
    Os(OsInfo),
    Close,
    HostSettings,
    /// The person wants another external editor.
    ChooseEditor,
    /// The server takes no keys: switch the host to a password and try again.
    UsePassword,
    /// The person wants another terminal beside this one.
    Split(Split),
    /// The person agreed to a shell in a container.
    Enter(Entry),
    /// Another order of the files was chosen.
    FilesSort(FilesSort),
    /// A folder was marked or unmarked, of the server or of this computer.
    Favorite {
        local: bool,
        path: String,
        on: bool,
    },
    /// The person agreed to start, stop or restart a container.
    Docker(crate::docker::DockerRequest),
    /// The pane was dragged to this width.
    SideWidth(f32),
    /// Something the person must know.
    Problem(String),
}

/// How the session stands on its tab.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Tile {
    /// There are others: the header, the pane and the status bar of the one
    /// worked in stand around all of them.
    pub beside: bool,
    /// Room for one more on the right, and below.
    pub right: bool,
    pub down: bool,
}

impl Default for Tile {
    fn default() -> Self {
        Self {
            beside: false,
            right: true,
            down: true,
        }
    }
}

/// Told how connecting ended. Dropped unanswered when the attempt is given up.
pub type Waiter = oneshot::Sender<Result<Session, String>>;

pub enum Phase {
    Connecting,
    Failed(SshError),
    Live,
    /// The shell is gone; `Some` when the connection was lost.
    Ended(Option<SshError>),
}

/// The next attempt to bring a lost connection back.
struct Retry {
    /// Seconds before it starts; `None` when it is under way.
    left: Option<u64>,
    _countdown: Task<()>,
}

pub enum Ask {
    HostKey(HostKeyPrompt),
    Secret(SecretPrompt),
    Prompt(AuthPrompt),
}

pub struct SessionTab {
    /// The host as it is in the list now.
    pub host: Host,
    /// The host as it was when this tab connected: where the tab really is.
    pub linked: Host,
    /// The hosts on the way to it, as they are now.
    pub route: Vec<Host>,
    pub phase: Phase,
    pub stage: Stage,
    pub ask: Option<Ask>,
    pub log: Vec<LogLine>,
    pub log_open: bool,
    pub exit: Option<(Option<u32>, Option<String>)>,
    pub terminal: Entity<TerminalView>,
    /// The person works in this session now.
    pub active: bool,
    pub tile: Tile,
    pub search_open: bool,
    /// The files, the snippets and the editor.
    pub side: Side,
    /// The container the shell is in; `None` for a shell of the host.
    pub inside: Option<Inside>,
    /// Whoever waits for this tab's connection: tunnels.
    waiters: Vec<Waiter>,
    env: ConnectEnv,
    pub(crate) look: TabLook,
    /// The menu of the right button and where it stands.
    menu: Option<(Point<Pixels>, Entity<PopupMenu>, Subscription)>,
    control: Option<ConnectControl>,
    secret: Entity<InputState>,
    pub(crate) remember: bool,
    /// Kept until the server lets us in; only then it is saved.
    /// Each with the host it is for: the way there may ask for its own.
    pending_secrets: Vec<(HostId, Secret, String)>,
    /// The host whose saved secret did not fit.
    skip_saved: Option<HostId>,
    /// The system asks the person whether Boxfish may have a saved secret.
    store_asks: bool,
    answers: Vec<Entity<InputState>>,
    answer_watch: Vec<Subscription>,
    shell: Option<ShellHandle>,
    session: Option<Session>,
    /// Errors of the connection in the words of the library, for the log.
    pub(crate) originals: Option<ssh::Events<String>>,
    connected_at: Option<Instant>,
    /// Connecting again by itself. The attempt is quiet: the old screen stays
    /// until the connection is back or the person is needed.
    retry: Option<Retry>,
    /// Such attempts in a row.
    attempts: usize,
    /// A shell of this server has been on the terminal.
    had_shell: bool,
    /// The folder the lost shell was in.
    folder: Option<String>,
    search: Entity<InputState>,
    found: SearchStatus,
    focus: FocusHandle,
    pub(crate) connecting: Option<Task<()>>,
    reading: Option<Task<()>>,
    watching: Option<Task<()>>,
    stats: Stats,
    measuring: Option<Task<()>>,
    _ticking: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<TabEvent> for SessionTab {}

/// The title of a question, naming the server when it is not the one the tab
/// is for.
fn on_the_way(title: String, jump: &Option<JumpHost>) -> String {
    match jump {
        Some(jump) => t!("{}: промежуточный «{}»", title, jump.name),
        None => title,
    }
}

/// The program a command line starts, without anything given to it.
fn program_of(command: &str) -> Option<String> {
    let plain = |c: char| c.is_alphanumeric() || "._+-".contains(c);
    for word in command.split_whitespace() {
        // `NAME=value` before a command may hold a secret, and a quoted value
        // goes on in the next words.
        if word.contains('=') && !word.contains(['\'', '"', '\\', '`', '(']) {
            continue;
        }
        if ["sudo", "time", "nohup"].contains(&word) {
            continue;
        }
        let name = word.rsplit('/').next()?;
        let fits = !name.is_empty() && !name.starts_with('-') && name.chars().count() <= 40;
        return (fits && name.chars().all(plain)).then(|| name.to_string());
    }
    None
}

/// "4 мин 12 с".
fn spent(took: Duration) -> String {
    let seconds = took.as_secs();
    match seconds {
        0..10 => {
            let seconds = format!("{:.1}", took.as_millis() as f64 / 1000.);
            t!("{seconds} с", seconds = boxfish_lang::decimal(&seconds))
        }
        10..60 => t!("{seconds} с", seconds = seconds),
        60..3600 => t!("{} мин {} с", seconds / 60, seconds % 60),
        _ => t!("{} ч {} мин", seconds / 3600, seconds / 60 % 60),
    }
}

/// "ошибка 1 · 2,4 с".
fn block_result(code: Option<i32>, took: Duration) -> SharedString {
    let time = spent(took);
    match code.unwrap_or(0) {
        0 => time,
        // Ctrl+C.
        130 => t!("прервано · {time}", time = time),
        code => t!("ошибка {code} · {time}", code = code, time = time),
    }
    .into()
}

fn stage_index(stage: Stage) -> usize {
    match stage {
        Stage::Network => 0,
        Stage::HostKey => 1,
        Stage::Auth => 2,
        Stage::Terminal => 3,
    }
}

impl SessionTab {
    pub fn new(
        host: Host,
        route: Vec<Host>,
        env: ConnectEnv,
        look: TabLook,
        inside: Option<Inside>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let terminal = cx.new(|cx| {
            TerminalView::new(
                TerminalConfig {
                    theme: look.theme.clone(),
                    font_family: look.font.clone(),
                    font_size: look.font_size,
                    options: look.options,
                    padding: 10.,
                    ..TerminalConfig::default()
                },
                window,
                cx,
            )
        });
        let secret = cx.new(|cx| InputState::new(window, cx).masked(true));
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Найти в терминале")));
        let subscriptions =
            vec![
                cx.subscribe_in(&terminal, window, Self::on_terminal_event),
                cx.subscribe_in(
                    &secret,
                    window,
                    |this, _, event: &InputEvent, window, cx| {
                        if matches!(event, InputEvent::PressEnter { .. }) {
                            this.send_secret(window, cx);
                        }
                    },
                ),
                cx.subscribe_in(&search, window, |this, input, event: &InputEvent, _, cx| {
                    match event {
                        InputEvent::Change => {
                            let query = input.read(cx).value();
                            this.found = this
                                .terminal
                                .update(cx, |terminal, cx| terminal.set_search(&query, cx));
                            cx.notify();
                        }
                        InputEvent::PressEnter { .. } => this.search_step(true, cx),
                        _ => {}
                    }
                }),
            ];
        // The status bar counts the minutes.
        let ticking = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(20))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        let mut this = Self {
            linked: host.clone(),
            route,
            host,
            phase: Phase::Connecting,
            stage: Stage::Network,
            ask: None,
            log: Vec::new(),
            log_open: false,
            exit: None,
            terminal,
            active: false,
            tile: Tile::default(),
            search_open: false,
            side: Side::default(),
            inside,
            waiters: Vec::new(),
            env,
            look,
            menu: None,
            control: None,
            secret,
            remember: false,
            pending_secrets: Vec::new(),
            skip_saved: None,
            store_asks: false,
            answers: Vec::new(),
            answer_watch: Vec::new(),
            shell: None,
            session: None,
            originals: None,
            connected_at: None,
            retry: None,
            attempts: 0,
            had_shell: false,
            folder: None,
            search,
            found: SearchStatus::default(),
            focus: cx.focus_handle(),
            connecting: None,
            reading: None,
            watching: None,
            stats: Stats::default(),
            measuring: None,
            _ticking: ticking,
            _subscriptions: subscriptions,
        };
        this.start(window, cx);
        this
    }

    /// The tab is going away: whoever waits for it learns it will not come.
    pub fn drop_waiters(&mut self) {
        self.waiters.clear();
    }

    pub fn wait_for_session(&mut self, waiter: Waiter) {
        self.waiters.push(waiter);
    }

    pub fn is_live(&self) -> bool {
        matches!(self.phase, Phase::Live)
    }

    /// The connection of the tab while its shell is open.
    pub fn session(&self) -> Option<&Session> {
        self.session.as_ref()
    }

    /// When the shell on the terminal was opened: another shell, another time.
    #[cfg(target_os = "macos")]
    pub fn shell_since(&self) -> Option<Instant> {
        self.connected_at
    }

    /// When the shell was opened; `None` before the first one.
    pub(crate) fn connected_since(&self) -> Option<Instant> {
        self.connected_at
    }

    /// What the terminal shows now.
    pub fn screen_text(&self, cx: &App) -> String {
        self.terminal.read(cx).screen_text()
    }

    /// What is typed into the password field and not sent yet.
    #[cfg(test)]
    pub fn typed_secret(&self, cx: &App) -> String {
        self.secret.read(cx).value().to_string()
    }

    pub(crate) fn pty_size(&self, cx: &App) -> PtySize {
        let (cols, rows) = self.terminal.read(cx).size();
        PtySize { cols, rows }
    }

    fn note(&mut self, text: impl Into<String>, error: bool) {
        let time_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_millis() as u64);
        self.log.push(LogLine {
            time_ms,
            text: text.into(),
            error,
        });
    }

    /// The error for the log, after what the library said about it.
    pub(crate) fn note_error(&mut self, error: &SshError) {
        let mut originals = self.originals.take();
        while let Some(text) = originals.as_mut().and_then(|events| events.try_recv()) {
            self.note(text, true);
        }
        self.note(error.to_string(), true);
    }

    /// Connects, or connects again in the same tab.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.retry = None;
        self.attempts = 0;
        self.begin(window, cx);
    }

    /// The host was edited and leads elsewhere now.
    pub(crate) fn moved(&self) -> bool {
        self.linked.target() != self.host.target() || self.linked.via != self.host.via
    }

    /// Whether the attempt under way is made without the person.
    fn quiet(&self) -> bool {
        self.retry
            .as_ref()
            .is_some_and(|retry| retry.left.is_none())
    }

    /// Whether the connection was lost and is being brought back.
    pub fn is_retrying(&self) -> bool {
        self.retry.is_some()
    }

    fn retry_later(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pause = RETRY_PAUSES[self.attempts.min(RETRY_PAUSES.len() - 1)];
        self.attempts += 1;
        let countdown = cx.spawn_in(window, async move |this, cx| {
            for left in (0..pause).rev() {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let told = this.update(cx, |this, cx| {
                    if let Some(retry) = &mut this.retry {
                        retry.left = Some(left.max(1));
                        cx.notify();
                    }
                });
                if told.is_err() {
                    return;
                }
            }
            this.update_in(cx, |this, window, cx| this.hurry(window, cx))
                .ok();
        });
        self.retry = Some(Retry {
            left: Some(pause),
            _countdown: countdown,
        });
        cx.notify();
    }

    /// Makes the awaited attempt now.
    pub fn hurry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(retry) = self.retry.as_mut().filter(|retry| retry.left.is_some()) else {
            return;
        };
        retry.left = None;
        if self.moved() {
            // Not the server that was lost: the person decides.
            return self.stop_retrying(cx);
        }
        self.begin(window, cx);
    }

    fn stop_retrying(&mut self, cx: &mut Context<Self>) {
        if self.quiet() {
            self.shutdown();
        }
        self.retry = None;
        self.attempts = 0;
        self.waiters.clear();
        cx.notify();
    }

    /// The quiet attempt needs the person: from now on it is a usual one.
    fn speak_up(&mut self) {
        if self.quiet() {
            self.retry = None;
            self.attempts = 0;
            self.phase = Phase::Connecting;
        }
    }

    fn begin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shutdown();
        let moved = self.moved();
        self.side_reconnects(moved, cx);
        if moved {
            // Another server from now on: agents and the person must not take
            // the old one's output for its own.
            self.terminal.read(cx).write(b"\x1bc\x1b]133;W;\x07");
            self.had_shell = false;
            self.folder = None;
        }
        self.linked = self.host.clone();
        if !self.quiet() {
            self.phase = Phase::Connecting;
            self.log_open = false;
        }
        self.stage = Stage::Network;
        self.store_asks = false;
        self.ask = None;
        self.log.clear();
        self.exit = None;
        self.pending_secrets.clear();
        let size = self.pty_size(cx);

        // Tabs of one host share its connection, unless the host was edited
        // and now points somewhere else.
        if let Some(session) = ssh::active_for(&self.host) {
            if self.inside.is_some() {
                self.enter(session, window, cx);
            } else {
                self.stage = Stage::Terminal;
                self.note(
                    t!("Соединение с сервером уже открыто, запускаю ещё одну оболочку"),
                    false,
                );
                self.originals = Some(session.originals());
                let opening = match self.host.blocks {
                    true => session.open_shell_in(size, self.folder.as_deref()),
                    false => session.open_shell(size, false),
                };
                self.connecting = Some(cx.spawn_in(window, async move |this, cx| {
                    let result = opening.await;
                    this.update_in(cx, |this, window, cx| match result {
                        Ok(shell) => this.go_live(session, shell, window, cx),
                        Err(error) => {
                            this.note_error(&error);
                            this.fail(error, window, cx);
                        }
                    })
                    .ok();
                }));
            }
        } else {
            let skip = self.skip_saved.take();
            let jump = |host: &Host| Jump {
                host: host.clone(),
                password: None,
                passphrase: None,
            };
            let options = ConnectOptions {
                known_hosts: self.env.known_hosts.clone(),
                ssh_dir: self.env.ssh_dir.clone(),
                use_agent: self.env.use_agent,
                keys: self.env.keys.clone(),
                // A container's shell is asked for once the connection is there.
                shell: self.inside.is_none().then_some(size),
                folder: self.folder.clone(),
                saved: self.env.secrets.clone().map(|store| Saved {
                    store,
                    skip,
                    patience: None,
                }),
                via: self.route.iter().map(jump).collect(),
                ..ConnectOptions::default()
            };
            let ssh::Connecting {
                mut events,
                control,
            } = ssh::connect(&self.host, options);
            self.control = Some(control);
            self.connecting = Some(cx.spawn_in(window, async move |this, cx| {
                while let Some(event) = events.recv().await {
                    let done = this.update_in(cx, |this, window, cx| {
                        this.on_connect_event(event, window, cx)
                    });
                    if done.is_err() {
                        break;
                    }
                }
            }));
        }
        if !self.quiet() {
            self.focus_content(window, cx);
        }
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    /// Lets go of the shell and of this tab's hold on the connection. The
    /// core closes the connection when nobody else holds it.
    pub fn shutdown(&mut self) {
        if let Some(control) = self.control.take() {
            control.cancel();
        }
        if let Some(shell) = self.shell.take() {
            shell.close();
        }
        self.session = None;
        self.connecting = None;
        self.reading = None;
        self.watching = None;
        self.measuring = None;
        self.originals = None;
        if let Some(inside) = &mut self.inside {
            inside.looking = None;
            inside.pending = None;
        }
    }

    fn on_connect_event(
        &mut self,
        event: ConnectEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            event,
            ConnectEvent::HostKey(_)
                | ConnectEvent::Secret(_)
                | ConnectEvent::Prompt(_)
                | ConnectEvent::StoreAsks(true)
        ) {
            self.speak_up();
        }
        match event {
            ConnectEvent::Stage(stage) => self.stage = stage,
            ConnectEvent::Log(line) => self.log.push(line),
            ConnectEvent::StoreAsks(asks) => self.store_asks = asks,
            ConnectEvent::HostKey(prompt) => {
                self.ask = Some(Ask::HostKey(prompt));
                self.focus_content(window, cx);
            }
            ConnectEvent::Secret(prompt) => {
                // The one sent before did not fit: it must not be saved.
                let id = self.saved_under(&prompt);
                self.pending_secrets.retain(|(host, ..)| *host != id);
                self.secret
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.ask = Some(Ask::Secret(prompt));
                self.focus_content(window, cx);
            }
            ConnectEvent::Prompt(prompt) => {
                self.answer_watch.clear();
                self.answers = prompt
                    .prompts
                    .iter()
                    .map(|line| cx.new(|cx| InputState::new(window, cx).masked(!line.echo)))
                    .collect();
                for (at, input) in self.answers.iter().enumerate() {
                    self.answer_watch.push(cx.subscribe_in(
                        input,
                        window,
                        move |this, _, event: &InputEvent, window, cx| {
                            if matches!(event, InputEvent::PressEnter { .. }) {
                                match this.answers.get(at + 1) {
                                    Some(next) => {
                                        next.update(cx, |input, cx| input.focus(window, cx))
                                    }
                                    None => this.send_answers(window, cx),
                                }
                            }
                        },
                    ));
                }
                self.ask = Some(Ask::Prompt(prompt));
                self.focus_content(window, cx);
            }
            ConnectEvent::Connected(connected) => {
                let ssh::Connected { session, shell } = *connected;
                if self.inside.is_some() {
                    #[cfg(target_os = "macos")]
                    cx.emit(TabEvent::Reauthenticated);
                    self.control = None;
                    self.ask = None;
                    self.remember(cx);
                    return self.enter(session, window, cx);
                }
                match shell {
                    Some(shell) => self.go_live(session, shell, window, cx),
                    None => self.fail(
                        SshError::Protocol(t!("сервер не открыл оболочку").into()),
                        window,
                        cx,
                    ),
                }
            }
            ConnectEvent::Failed(error) => self.fail(error, window, cx),
        }
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    /// The host a question is about.
    fn asked_host(&self, jump: &Option<JumpHost>) -> HostId {
        jump.as_ref()
            .map_or_else(|| self.host.id.clone(), |jump| jump.id.clone())
    }

    /// Where the answer to a question is kept: the password of a kept key is
    /// the key's, whichever host asked.
    fn saved_under(&self, prompt: &SecretPrompt) -> String {
        match &prompt.kind {
            SecretKind::Passphrase {
                key_id: Some(key), ..
            } => key.clone(),
            _ => self.asked_host(&prompt.jump),
        }
    }

    pub(crate) fn fail(&mut self, error: SshError, window: &mut Window, cx: &mut Context<Self>) {
        // Next time ask, instead of sending the same saved secret again.
        let (id, root) = match &error {
            SshError::Jump { id, error, .. } => (id, &**error),
            error => (&self.host.id, error),
        };
        self.skip_saved = matches!(root, SshError::WrongPassword | SshError::WrongPassphrase(_))
            .then(|| id.clone());
        self.control = None;
        self.ask = None;
        self.pending_secrets.clear();
        if let Some(inside) = &mut self.inside {
            // The next attempt may come much later: it is asked about again.
            inside.approved = false;
        }
        let text = capitalized(&error.to_string());
        for waiter in self.waiters.drain(..) {
            let _ = waiter.send(Err(text.clone()));
        }
        // A server that hangs up while it is told who comes has refused:
        // knocking again and again would get this address banned.
        if self.quiet() && error.may_pass() && self.stage != Stage::Auth {
            self.shutdown();
            return self.retry_later(window, cx);
        }
        self.retry = None;
        self.attempts = 0;
        self.log_open = true;
        self.phase = Phase::Failed(error);
        self.focus_content(window, cx);
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    pub(crate) fn go_live(
        &mut self,
        session: Session,
        shell: Shell,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remember(cx);
        let quiet = self.quiet();
        self.retry = None;
        self.folder = None;
        let mut lines = Vec::new();
        let again = std::mem::replace(&mut self.had_shell, true);
        if again {
            // What the old shell printed stays above.
            let now = Timestamp::now().to_zoned_datetime(TimeZone::system());
            let time = now.strftime("%H:%M");
            lines.push(match &self.inside {
                Some(_) => t!("Вошёл снова в {}", time),
                None => t!("Подключился снова в {}", time),
            });
        }
        if let Some(inside) = &mut self.inside {
            let last = inside.last.replace(inside.id.clone());
            if last.is_some_and(|last| last != inside.id) {
                lines.push(t!(
                    "Контейнер «{name}» пересоздан, это новый: {id}",
                    name = inside.name,
                    id = &inside.id.as_str()[..12]
                ));
            }
            // Another time it is looked up and asked about again.
            inside.approved = false;
        }
        if !lines.is_empty() {
            let lines: String = lines
                .iter()
                .map(|line| format!("\r\n\x1b[2m── {line} ──\x1b[0m"))
                .collect();
            let text = format!("{TIDY}{lines}\r\n");
            self.terminal.read(cx).write(text.as_bytes());
        }
        let Shell { handle, mut events } = shell;
        self.control = None;
        self.ask = None;
        self.log_open = false;
        self.originals.get_or_insert_with(|| session.originals());
        self.phase = Phase::Live;
        self.connected_at = Some(Instant::now());
        // The grid may have changed while the connection was made.
        handle.resize(self.pty_size(cx));
        let writer = self.terminal.read(cx).writer();
        let inside = self.inside.is_some();
        self.reading = Some(cx.spawn_in(window, async move |this, cx| {
            // What Docker says when there is no shell comes first.
            let mut head = Vec::new();
            while let Some(event) = events.recv().await {
                match event {
                    ShellEvent::Output(bytes) => {
                        if inside {
                            let room = HEAD.saturating_sub(head.len());
                            if head.is_empty() {
                                this.update(cx, |this, cx| this.repeat_size(cx)).ok();
                            }
                            head.extend_from_slice(&bytes[..bytes.len().min(room)]);
                        }
                        writer.write(&bytes);
                        while writer.pending_bytes() > HIGH_WATER {
                            cx.background_executor()
                                .timer(Duration::from_millis(4))
                                .await;
                        }
                    }
                    ShellEvent::Exit { code, signal } => {
                        this.update(cx, |this, _| this.exit = Some((code, signal)))
                            .ok();
                    }
                    ShellEvent::Closed(lost) => {
                        this.update_in(cx, |this, window, cx| this.ended(lost, &head, window, cx))
                            .ok();
                        break;
                    }
                }
            }
        }));
        self.shell = Some(handle);
        let os = session.os();
        let mut changes = session.subscribe();
        self.watching = Some(cx.spawn(async move |this, cx| {
            while let Some(event) = changes.recv().await {
                if let SessionEvent::Os(os) = event {
                    this.update(cx, |_, cx| cx.emit(TabEvent::Os(os))).ok();
                }
            }
        }));
        for waiter in self.waiters.drain(..) {
            let _ = waiter.send(Ok(session.clone()));
        }
        // The server's numbers would pass for the container's.
        if self.inside.is_none() {
            self.measure(session.clone(), cx);
        }
        self.session = Some(session);
        self.side_live(window, cx);
        cx.emit(TabEvent::Connected(os));
        cx.emit(TabEvent::Changed);
        if !quiet {
            self.focus_content(window, cx);
        }
        cx.notify();
    }

    /// `docker exec` loses a size that changes while it starts, and a new
    /// terminal gets its real one just then: the program inside would keep
    /// 80x24. The same size again is no news to the server, hence the step.
    fn repeat_size(&mut self, cx: &mut Context<Self>) {
        let since = self.connected_at;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(EXEC_STARTS).await;
            let _ = this.update(cx, |this, cx| {
                let shell = this.shell.as_ref().filter(|_| this.connected_at == since);
                if let Some(shell) = shell {
                    let size = this.pty_size(cx);
                    let rows = size.rows.saturating_sub(1).max(1);
                    shell.resize(PtySize { rows, ..size });
                    shell.resize(size);
                }
            });
        })
        .detach();
    }

    /// Saves the secrets that let us in. The store may ask the person, so the
    /// session does not wait for it.
    fn remember(&mut self, cx: &mut Context<Self>) {
        let pending = std::mem::take(&mut self.pending_secrets);
        let Some(store) = self.env.secrets.clone().filter(|_| !pending.is_empty()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            for (host, secret, value) in pending {
                let saved =
                    secrets::aside(&store, move |store, _| store.set(&host, secret, &value)).await;
                // A tab closed meanwhile does not call the others off.
                let Err(error) = saved else { continue };
                this.update(cx, |this, _| {
                    // It starts with what failed.
                    this.note(capitalized(&error_text(&error)), true);
                    this.note(
                        t!(
                            "Исходный текст ошибки: {error}",
                            error = format_args!("{:#}", error)
                        ),
                        true,
                    );
                })
                .ok();
            }
            this.update(cx, |_, cx| cx.emit(TabEvent::Remembered)).ok();
        })
        .detach();
    }

    /// Looks at the server again and again while the person works here.
    fn measure(&mut self, session: Session, cx: &mut Context<Self>) {
        self.stats = Stats::default();
        self.measuring = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(wanted) = this.update(cx, |this, _| this.active && this.look.stats) else {
                    return;
                };
                if wanted {
                    let found = session.stats().await.ok().flatten();
                    let gave_up = this.update(cx, |this, cx| {
                        this.stats.take(found);
                        cx.notify();
                        this.stats.gave_up()
                    });
                    if !matches!(gave_up, Ok(false)) {
                        return;
                    }
                }
                let Ok(pause) = this.update(cx, |this, _| this.stats.pause()) else {
                    return;
                };
                cx.background_executor().timer(pause).await;
            }
        }));
    }

    fn ended(
        &mut self,
        lost: Option<SshError>,
        head: &[u8],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(inside) = self.inside.as_mut().filter(|_| lost.is_none()) {
            let code = self.exit.as_ref().and_then(|(code, _)| *code);
            inside.note = ssh::exec_failure(code, &String::from_utf8_lossy(head))
                .map(|failure| crate::container::words(&failure, &inside.name));
        }
        self.shell = None;
        self.session = None;
        self.watching = None;
        self.measuring = None;
        if let Some(error) = &lost {
            self.note_error(error);
            self.side_lost(&capitalized(&error.to_string()), cx);
        }
        self.originals = None;
        self.sync_docker(cx);
        if self.connected_at.is_some_and(|at| at.elapsed() >= STEADY) {
            self.attempts = 0;
        }
        if lost.is_some() {
            let terminal = self.terminal.read(cx);
            // What becomes of the command that was running is not known.
            terminal.write(b"\x18\x1b]133;D;130\x07");
            self.folder = terminal.folder().filter(|_| self.linked.blocks);
            // Never back into a container by itself: on a production server
            // that is asked about.
            if self.look.reconnect && self.inside.is_none() {
                self.retry_later(window, cx);
            }
        }
        self.phase = Phase::Ended(lost);
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    fn on_terminal_event(
        &mut self,
        terminal: &Entity<TerminalView>,
        event: &TerminalEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TerminalEvent::Input(bytes) => {
                if let Some(shell) = &self.shell {
                    shell.write(bytes.clone());
                }
            }
            TerminalEvent::Resized { cols, rows, .. } => {
                if let Some(shell) = &self.shell {
                    shell.resize(PtySize {
                        cols: *cols,
                        rows: *rows,
                    });
                }
            }
            TerminalEvent::OpenUrl(url) => cx.open_url(url),
            TerminalEvent::ClipboardWrite(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))
            }
            TerminalEvent::PasteConfirm { text, lines } => {
                let (terminal, text) = (terminal.clone(), text.clone());
                let title = SharedString::from(t!("Вставить строк: {lines}?", lines = lines));
                window.open_alert_dialog(cx, move |dialog, _, _| {
                    let (terminal, text) = (terminal.clone(), text.clone());
                    dialog
                        .title(title.clone())
                        .description(t!(
                            "Оболочка выполнит каждую строку сразу, не дожидаясь Enter."
                        ))
                        .button_props(
                            DialogButtonProps::default()
                                .show_cancel(true)
                                .cancel_text(t!("Отмена"))
                                .ok_text(t!("Вставить")),
                        )
                        .on_ok(move |_, window, cx| {
                            terminal.update(cx, |terminal, cx| {
                                terminal.paste_confirmed(&text, cx);
                                window.focus(&terminal.focus_handle(cx), cx);
                            });
                            true
                        })
                });
            }
            TerminalEvent::Menu(at) => self.open_menu(*at, window, cx),
            TerminalEvent::CommandDone { id, code, took } => {
                // A command cut off by a lost connection has not ended.
                if self.look.notify
                    && self.is_live()
                    && self.linked.blocks
                    && self.inside.is_none()
                    && *took >= LONG_COMMAND
                    && !window.is_window_active()
                {
                    self.announce(*id, *code, *took, cx);
                }
            }
            TerminalEvent::TitleChanged(_) | TerminalEvent::Bell => {}
        }
    }

    /// Tells through the system that a long command has ended. Only the name of
    /// the program is told: the rest may hold a password, and the system keeps
    /// notifications unencrypted.
    fn announce(&self, id: u64, code: Option<i32>, took: Duration, cx: &mut Context<Self>) {
        let command = self.terminal.read(cx).block_text(id);
        let program = command.and_then(|(command, _)| program_of(&command));
        let result = match code.unwrap_or(0) {
            0 => t!("команда выполнена").to_string(),
            130 => t!("команда прервана").to_string(),
            code => t!("ошибка {code}", code = code),
        };
        let body = match program {
            Some(program) => format!("{program} · {}", spent(took)),
            None => spent(took),
        };
        cx.show_system_notification(SystemNotification {
            tag: format!("{COMMAND_DONE}{}", cx.entity_id()).into(),
            title: format!("{}: {result}", self.host.name).into(),
            body: body.into(),
            actions: Vec::new(),
        });
    }

    #[cfg(test)]
    pub fn menu_open(&self) -> bool {
        self.menu.is_some()
    }

    fn open_menu(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let terminal = self.terminal.read(cx);
        let nothing = terminal.selection_text().is_none();
        let focus = terminal.focus_handle(cx);
        let menu = PopupMenu::build(window, cx, |menu, _, _| {
            menu.action_context(focus)
                .menu_with_disabled(t!("Копировать"), Box::new(CopySelection), nothing)
                .menu(t!("Вставить"), Box::new(PasteClipboard))
                .menu(t!("Выделить всё"), Box::new(SelectAll))
                .separator()
                .menu(t!("Найти"), Box::new(FindInTerminal))
        });
        let closed = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        });
        window.focus(&menu.focus_handle(cx), cx);
        self.menu = Some((at, menu, closed));
        cx.notify();
    }

    /// Puts the keyboard where the next key belongs.
    pub fn focus_content(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.active {
            return;
        }
        match (&self.phase, &self.ask) {
            (Phase::Live | Phase::Ended(_), _) => {
                let handle = match (&self.side.editor, &self.side.log) {
                    _ if self.side.container.is_some() => {
                        let container = self.side.container.as_ref();
                        container.map_or_else(
                            || self.terminal.focus_handle(cx),
                            |log| log.focus_handle(cx),
                        )
                    }
                    _ if self.side.paired => self.side.computer.as_ref().unwrap().focus_handle(cx),
                    _ if !self.side.file_shown => self.terminal.focus_handle(cx),
                    (Some(editor), _) => editor.focus_handle(cx),
                    (_, Some(log)) => log.focus_handle(cx),
                    _ => self.terminal.focus_handle(cx),
                };
                window.focus(&handle, cx);
            }
            (_, Some(Ask::Secret(_))) => {
                self.secret.update(cx, |input, cx| input.focus(window, cx))
            }
            (_, Some(Ask::Prompt(_))) if !self.answers.is_empty() => {
                self.answers[0].update(cx, |input, cx| input.focus(window, cx))
            }
            // A key of a server is trusted with a deliberate click or Tab,
            // never with a stray Enter.
            _ => self.focus.focus(window, cx),
        }
    }

    /// How this tab's terminals look.
    pub fn terminal_config(&self) -> TerminalConfig {
        TerminalConfig {
            theme: self.look.theme.clone(),
            font_family: self.look.font.clone(),
            font_size: self.look.font_size,
            options: self.look.options,
            padding: 10.,
            ..TerminalConfig::default()
        }
    }

    /// Texts the fields keep, in the language of now.
    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |input, cx| {
            input.set_placeholder(t!("Найти в терминале"), window, cx)
        });
        if let Some(log) = &self.side.log {
            log.update(cx, |log, cx| log.language_changed(window, cx));
        }
        if let Some(log) = &self.side.container {
            log.update(cx, |log, cx| log.language_changed(window, cx));
        }
        cx.notify();
    }

    pub fn set_look(&mut self, look: TabLook, cx: &mut Context<Self>) {
        self.terminal.update(cx, |terminal, cx| {
            terminal.set_theme(look.theme.clone(), cx);
            terminal.set_font_family(look.font.clone(), cx);
            terminal.set_font_size(look.font_size, cx);
            terminal.set_options(look.options, cx);
        });
        if let Some(log) = &self.side.log {
            log.update(cx, |log, cx| log.set_look(&look, cx));
        }
        if let Some(log) = &self.side.container {
            log.update(cx, |log, cx| log.set_look(&look, cx));
        }
        if !look.reconnect && self.retry.is_some() {
            self.stop_retrying(cx);
        }
        if let Some(files) = self
            .side
            .files
            .as_ref()
            .filter(|_| self.look.editor != look.editor)
        {
            files.update(cx, |files, cx| {
                files.set_external_editor(look.editor.clone(), cx)
            });
        }
        if let Some(files) = &self.side.files {
            files.update(cx, |files, cx| files.set_sort(look.files_sort, cx));
        }
        if let Some(local) = &self.side.computer {
            let folders = look.local_favorites.clone();
            local.update(cx, |local, cx| local.set_favorites(Some(folders), cx));
        }
        self.look = look;
        self.versions_changed(cx);
        cx.notify();
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shutdown();
        self.sync_docker(cx);
        // Dropped unanswered: the tunnel learns the attempt was given up.
        self.waiters.clear();
        match self.losses(cx).is_empty() {
            true => cx.emit(TabEvent::Close),
            // Unsaved work: only the attempt is cancelled, the tab stays.
            false => self.back_to_work(window, cx),
        }
    }

    /// Leaves the connection screen for the session that was there before.
    fn back_to_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ask = None;
        self.phase = Phase::Ended(None);
        self.focus_content(window, cx);
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    fn trust_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let (Some(Ask::HostKey(_)), Some(control)) = (&self.ask, &self.control) {
            control.trust_host_key(true);
            self.ask = None;
            self.focus_content(window, cx);
            cx.notify();
        }
    }

    fn send_secret(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(Ask::Secret(prompt)), Some(control)) = (&self.ask, &self.control) else {
            return;
        };
        let value = self.secret.read(cx).value().to_string();
        if value.is_empty() {
            return;
        }
        // The field must not keep what was typed.
        self.secret
            .update(cx, |input, cx| input.set_value("", window, cx));
        if self.remember {
            let secret = match prompt.kind {
                SecretKind::Password => Secret::Password,
                SecretKind::Passphrase { .. } => Secret::Passphrase,
            };
            let id = self.saved_under(prompt);
            self.pending_secrets.push((id, secret, value.clone()));
        }
        control.send_secret(Some(SecretText::from(value)));
        self.ask = None;
        self.focus_content(window, cx);
        cx.notify();
    }

    fn send_answers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(Ask::Prompt(_)), Some(control)) = (&self.ask, &self.control) else {
            return;
        };
        let answers = self
            .answers
            .iter()
            .map(|input| input.read(cx).value().to_string())
            .collect();
        control.answer_prompt(Some(answers));
        self.answers.clear();
        self.answer_watch.clear();
        self.ask = None;
        self.focus_content(window, cx);
        cx.notify();
    }

    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Live | Phase::Ended(_)) {
            return;
        }
        if let Some(log) = &self.side.container {
            return log.update(cx, |log, cx| log.open_search(window, cx));
        }
        // The editor has a search of its own.
        if self.side.file_shown {
            if let Some(log) = &self.side.log {
                log.update(cx, |log, cx| log.focus_word(window, cx));
            }
            return;
        }
        self.search_open = true;
        self.search.update(cx, |input, cx| input.focus(window, cx));
        let query = self.search.read(cx).value();
        self.found = self
            .terminal
            .update(cx, |terminal, cx| terminal.set_search(&query, cx));
        cx.notify();
    }

    fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = false;
        self.terminal
            .update(cx, |terminal, cx| terminal.clear_search(cx));
        self.focus_content(window, cx);
        cx.notify();
    }

    fn search_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.found = self.terminal.update(cx, |terminal, cx| {
            if forward {
                terminal.search_next(cx);
            } else {
                terminal.search_prev(cx);
            }
            terminal.search_status()
        });
        cx.notify();
    }

    // ---- The connection screen ----

    fn steps(&self, cx: &App) -> impl IntoElement {
        let names = [t!("Сеть"), t!("Ключ сервера"), t!("Вход"), t!("Терминал")];
        let theme = cx.theme();
        let at = stage_index(self.stage);
        let failed = matches!(self.phase, Phase::Failed(_));
        let waiting = self.ask.is_some();
        h_flex()
            .items_start()
            .mt(px(34.))
            .mb(px(26.))
            .children(names.iter().enumerate().map(|(i, name)| {
                let node = h_flex()
                    .flex_none()
                    .size(px(28.))
                    .justify_center()
                    .rounded_full()
                    .border_2()
                    .bg(theme.background)
                    .text_size(px(13.));
                let node = if i < at {
                    node.border_color(theme.success)
                        .bg(theme.success)
                        .text_color(theme.success_foreground)
                        .child(Icon::new(IconName::Check).size(px(15.)))
                } else if i > at {
                    node.border_color(theme.border)
                        .text_color(theme.muted_foreground)
                        .child((i + 1).to_string())
                } else if failed {
                    node.border_color(theme.danger)
                        .bg(theme.danger)
                        .text_color(theme.danger_foreground)
                        .child(Icon::new(IconName::X).size(px(15.)))
                } else if waiting {
                    node.border_color(theme.primary)
                        .child(div().size(px(8.)).rounded_full().bg(theme.primary))
                } else {
                    node.border_color(theme.border)
                        .child(Spinner::new().small().color(theme.primary))
                };
                v_flex()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .when(i + 1 < names.len(), |this| {
                        this.child(
                            div()
                                .absolute()
                                .top(px(13.))
                                .left(relative(0.5))
                                .w_full()
                                .h(px(2.))
                                .bg(if i < at { theme.success } else { theme.border }),
                        )
                    })
                    .child(node)
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(if i <= at {
                                theme.foreground
                            } else {
                                theme.muted_foreground
                            })
                            .child(*name),
                    )
            }))
    }

    fn card(title: impl Into<SharedString>, cx: &App) -> Div {
        let theme = cx.theme();
        v_flex()
            .p_4()
            .gap(px(10.))
            .rounded(px(8.))
            .bg(theme.popover)
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title.into()),
            )
    }

    fn dim(text: impl Into<SharedString>, cx: &App) -> Div {
        div()
            .text_color(cx.theme().muted_foreground)
            .child(text.into())
    }

    fn fingerprint(text: String, cx: &App) -> Div {
        let theme = cx.theme();
        div()
            .px(px(11.))
            .py(px(9.))
            .rounded(px(6.))
            .bg(theme.sidebar)
            .font_family(theme.mono_font_family.clone())
            .text_size(px(13.))
            .child(text)
    }

    fn cancel_button(&self, cx: &Context<Self>) -> Button {
        Button::new("ask-cancel")
            .label(t!("Отмена"))
            .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx)))
    }

    fn ask_card(&self, ask: &Ask, cx: &Context<Self>) -> AnyElement {
        match ask {
            Ask::HostKey(prompt) => {
                let print = format!("{} {}", prompt.algorithm, prompt.fingerprint);
                let (title, text, button) = match &prompt.kind {
                    HostKeyKind::New => (
                        t!("Новый сервер").to_string(),
                        t!(
                            "Раньше ты сюда не подключался. Сверь отпечаток с тем, что видно на \
                         самом сервере."
                        )
                        .to_string(),
                        Button::new("trust-key")
                            .primary()
                            .label(t!("Доверять и подключиться")),
                    ),
                    HostKeyKind::OtherAlgorithm { known } => (
                        t!("Сервер показал ключ другого типа").to_string(),
                        t!(
                            "Для этого сервера записан ключ {}, а сейчас он предъявил {}. Сравнить \
                             их нельзя. Так бывает после обновления сервера, но так же выглядит \
                             подмена. Доверяй, только если отпечаток совпал с тем, что видно на \
                             самом сервере.",
                            known.join(", "),
                            prompt.algorithm
                        ),
                        Button::new("trust-key")
                            .danger()
                            .label(t!("Доверять новому ключу")),
                    ),
                };
                Self::card(on_the_way(title, &prompt.jump), cx)
                    .id("ask-host-key")
                    .test_support()
                    .child(Self::dim(text, cx))
                    .child(Self::fingerprint(print, cx))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(button.on_click(
                                cx.listener(|this, _, window, cx| this.trust_key(window, cx)),
                            ))
                            .child(self.cancel_button(cx)),
                    )
                    .into_any_element()
            }
            Ask::Secret(prompt) => {
                let (title, label, wrong) = match &prompt.kind {
                    SecretKind::Password => (
                        t!(
                            "Пароль для {}",
                            prompt
                                .jump
                                .as_ref()
                                .map_or(&self.linked.user, |jump| &jump.user)
                        ),
                        t!("Пароль"),
                        t!("Пароль не подошёл. Попробуй ещё раз."),
                    ),
                    SecretKind::Passphrase { .. } => (
                        t!("Пароль ключа").to_string(),
                        t!("Пароль ключа"),
                        t!("Пароль не подошёл к ключу. Попробуй ещё раз."),
                    ),
                };
                let key = match &prompt.kind {
                    SecretKind::Passphrase { key_path, .. } => Some(key_path.to_string()),
                    SecretKind::Password => None,
                };
                Self::card(on_the_way(title, &prompt.jump), cx)
                    .id("ask-secret")
                    .test_support()
                    .children(key.map(|path| {
                        Self::dim(path, cx)
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(13.))
                    }))
                    .when(prompt.retry, |this| {
                        this.child(
                            div()
                                .id("secret-wrong")
                                .test_support()
                                .text_color(cx.theme().danger)
                                .child(wrong),
                        )
                    })
                    .child(
                        Input::new(&self.secret)
                            .id("secret")
                            .aria_label(label)
                            .mask_toggle(),
                    )
                    .child(
                        Checkbox::new("remember")
                            .label(t!("Запомнить"))
                            .checked(self.remember)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.remember = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        h_flex().gap_2().child(
                            Button::new("send-secret")
                                .primary()
                                .label(t!("Войти"))
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.send_secret(window, cx)),
                                ),
                        ),
                    )
                    .into_any_element()
            }
            Ask::Prompt(prompt) => {
                let title = match prompt.name.trim() {
                    "" => t!("Сервер спрашивает").to_string(),
                    name => name.to_string(),
                };
                Self::card(on_the_way(title, &prompt.jump), cx)
                    .id("ask-prompt")
                    .test_support()
                    .when(!prompt.instructions.trim().is_empty(), |this| {
                        this.child(Self::dim(prompt.instructions.clone(), cx))
                    })
                    .children(prompt.prompts.iter().zip(&self.answers).enumerate().map(
                        |(at, (line, input))| {
                            let label = line.text.trim().trim_end_matches(':').to_string();
                            v_flex()
                                .gap_1()
                                .child(Self::dim(label.clone(), cx).text_size(px(13.)))
                                .child(
                                    Input::new(input)
                                        .id(SharedString::from(format!("answer-{at}")))
                                        .aria_label(label),
                                )
                        },
                    ))
                    .child(
                        h_flex().gap_2().child(
                            Button::new("send-answers")
                                .primary()
                                .label(t!("Ответить"))
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.send_answers(window, cx)
                                    }),
                                ),
                        ),
                    )
                    .into_any_element()
            }
        }
    }

    fn failure_card(&self, error: &SshError, cx: &Context<Self>) -> AnyElement {
        // The one in between is told about as fully as the host itself.
        let (jump, error) = match error {
            SshError::Jump { id, name, error } => (Some((id, name)), &**error),
            error => (None, error),
        };
        let user = jump
            .and_then(|(id, _)| self.route.iter().find(|host| host.id == *id))
            .map_or(&self.linked.user, |host| &host.user);
        let refusal = |title: &str, text: String, print: Option<String>, tail: Option<String>| {
            (title.to_string(), text, print, tail, true)
        };
        let (title, text, print, tail, refused) = match error {
            SshError::WrongPassword => (
                t!("Сервер не принял пароль").to_string(),
                t!(
                    "Проверь пароль для пользователя {user} и попробуй ещё раз.",
                    user = user
                ),
                None,
                None,
                false,
            ),
            SshError::HostKeyChanged {
                algorithm,
                fingerprint,
                known_hosts,
                line,
                ..
            } => refusal(
                t!("Ключ сервера изменился"),
                t!(
                    "Сервер предъявил не тот ключ, который записан для него. Так бывает после \
                 переустановки сервера, но так же выглядит перехват соединения. Подключение \
                 остановлено."
                )
                .into(),
                Some(format!("{algorithm} {fingerprint}")),
                Some(t!(
                    "Если ключ сменили намеренно, удали строку {} из файла {} и подключись \
                     снова.",
                    line,
                    known_hosts
                )),
            ),
            SshError::HostKeyRevoked {
                algorithm,
                fingerprint,
                known_hosts,
                line,
                ..
            } => refusal(
                t!("Ключ сервера отозван"),
                t!(
                    "Этот ключ помечен как отозванный: подключаться с ним нельзя. Подключение \
                 остановлено."
                )
                .into(),
                Some(format!("{algorithm} {fingerprint}")),
                Some(t!(
                    "Пометка @revoked: строка {} файла {}.",
                    line,
                    known_hosts
                )),
            ),
            SshError::HostCertificateUnsupported => refusal(
                t!("Сервер предъявил сертификат"),
                capitalized(&error.to_string()),
                None,
                None,
            ),
            SshError::KnownHosts(_) => refusal(
                t!("Файл known_hosts не читается"),
                t!(
                    "{}. Без него нельзя проверить ключ сервера, подключение остановлено.",
                    capitalized(&error.to_string())
                ),
                None,
                None,
            ),
            other => (
                t!("Не удалось подключиться").to_string(),
                capitalized(&other.to_string()),
                None,
                None,
                false,
            ),
        };
        let title = match jump {
            Some((_, name)) => t!(
                "{title}: промежуточный «{name}»",
                title = title,
                name = name
            ),
            None => title,
        };
        // A host set up for keys on a server that only takes passwords.
        let by_password = match error {
            // The button changes the host of this tab, not the one on the way.
            _ if jump.is_some() => false,
            SshError::KeyNotAllowed(methods) => {
                methods.contains("password") || methods.contains("keyboard-interactive")
            }
            SshError::NoKeys => true,
            _ => false,
        };
        let again = Button::new("connect-again")
            .label(t!("Подключиться снова"))
            .on_click(cx.listener(|this, _, window, cx| this.start(window, cx)));
        Self::card(title, cx)
            .id("failure")
            .test_support()
            .child(Self::dim(text, cx))
            .children(print.map(|print| Self::fingerprint(print, cx)))
            .children(tail.map(|tail| Self::dim(tail, cx)))
            .child(
                h_flex()
                    .gap_2()
                    // A refused key has no way around it: trying again only
                    // helps after the file was fixed.
                    .when(by_password, |this| {
                        this.child(
                            Button::new("use-password")
                                .primary()
                                .label(t!("Войти по паролю"))
                                .on_click(
                                    cx.listener(|_, _, _, cx| cx.emit(TabEvent::UsePassword)),
                                ),
                        )
                    })
                    .child(if refused || by_password {
                        again
                    } else {
                        again.primary()
                    })
                    .when(self.side.has_file(), |this| {
                        this.child(Button::new("back-to-file").label(t!("К файлу")).on_click(
                            cx.listener(|this, _, window, cx| {
                                this.back_to_work(window, cx);
                                this.show_file(true, window, cx);
                            }),
                        ))
                    })
                    .child(
                        Button::new("host-settings")
                            .label(t!("Настройки хоста"))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(TabEvent::HostSettings))),
                    ),
            )
            .into_any_element()
    }

    fn log_view(&self, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        let start = self.log.first().map_or(0, |line| line.time_ms);
        v_flex()
            .id("connect-log")
            .test_support()
            .mt_4()
            .px(px(14.))
            .py_3()
            .rounded(px(8.))
            .bg(rgba_color(self.look.theme.background))
            .border_1()
            .border_color(theme.border)
            .font_family(theme.mono_font_family.clone())
            .text_size(px(12.5))
            .line_height(px(20.))
            .text_color(rgba_color(self.look.theme.foreground))
            .when(self.log.is_empty(), |this| {
                this.child(Self::dim(t!("Пока пусто"), cx))
            })
            .children(self.log.iter().map(|line| {
                let seconds = line.time_ms.saturating_sub(start) as f32 / 1000.;
                h_flex()
                    .items_start()
                    .gap_3()
                    .child(
                        div()
                            .flex_none()
                            .w(px(44.))
                            .text_right()
                            .opacity(0.6)
                            .child(format!("{seconds:.2}")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when(line.error, |this| {
                                this.text_color(rgba_color(self.look.theme.ansi[1]))
                            })
                            .child(line.text.clone()),
                    )
            }))
    }

    fn log_button(&self, cx: &Context<Self>) -> Button {
        Button::new("toggle-log")
            .label(if self.log_open {
                t!("Скрыть журнал")
            } else {
                t!("Показать журнал")
            })
            .on_click(cx.listener(|this, _, _, cx| {
                this.log_open = !this.log_open;
                cx.notify();
            }))
    }

    fn connect_view(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let failed = matches!(self.phase, Phase::Failed(_));
        let status = match self.stage {
            Stage::Network => t!("Соединяюсь с {}…", self.linked.address),
            Stage::HostKey => t!("Проверяю ключ сервера…").to_string(),
            Stage::Auth => t!("Вхожу как {}…", self.linked.user),
            Stage::Terminal => t!("Открываю терминал…").to_string(),
        };
        let middle = match (&self.phase, &self.ask) {
            (Phase::Failed(error), _) => self.failure_card(error, cx),
            (_, Some(ask)) => self.ask_card(ask, cx),
            _ if self.store_asks => v_flex()
                .id("connect-store")
                .test_support()
                .gap_1()
                .text_center()
                .child(secrets::waits_text())
                .child(Self::dim(secrets::waits_hint(), cx))
                .into_any_element(),
            _ => div()
                .id("connect-status")
                .test_support()
                .text_center()
                .text_color(theme.muted_foreground)
                .child(status)
                .into_any_element(),
        };
        let column =
            v_flex()
                .w_full()
                .max_w(px(520.))
                .child(
                    h_flex()
                        .gap_3()
                        .child(os_badge(self.host.os.as_ref(), 44., cx))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(18.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(self.title()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .font_family(theme.mono_font_family.clone())
                                        .text_size(px(13.))
                                        .text_color(theme.muted_foreground)
                                        .child(self.linked.target()),
                                ),
                        )
                        .child(self.log_button(cx))
                        .when(!failed, |this| {
                            this.child(Button::new("cancel-connect").label(t!("Отмена")).on_click(
                                cx.listener(|this, _, window, cx| this.cancel(window, cx)),
                            ))
                        }),
                )
                .child(self.steps(cx))
                .child(middle)
                .when(self.log_open, |this| this.child(self.log_view(cx)));
        div()
            .id("connect-screen")
            .size_full()
            .child(
                h_flex()
                    .w_full()
                    .justify_center()
                    .items_start()
                    .px_6()
                    .pt(px(if self.tile.beside { 20. } else { 64. }))
                    .pb_6()
                    .child(column),
            )
            .overflow_y_scrollbar()
    }

    // ---- The session ----

    fn header(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let narrow = window.viewport_size().width <= px(800.);
        let shell = matches!(self.phase, Phase::Live | Phase::Ended(_));
        let theme = cx.theme();
        let name = match &self.inside {
            Some(inside) => inside.name.clone(),
            None => self.host.name.clone(),
        };
        let target = match &self.inside {
            Some(_) => t!("контейнер на {host}", host = self.host.name),
            None => self.linked.target(),
        };
        h_flex()
            .flex_none()
            .h(px(40.))
            .pl_4()
            .pr_2()
            .gap_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .min_w(px(48.))
                    .max_w(relative(0.4))
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name),
            )
            // In a narrow window the buttons need the room of an open file.
            .when(!narrow || !self.side.has_file(), |this| {
                this.child(
                    div()
                        .id("session-target")
                        .test_support()
                        .min_w_0()
                        .truncate()
                        .font_family(theme.mono_font_family.clone())
                        .text_size(px(13.))
                        .text_color(theme.muted_foreground)
                        .child(target),
                )
            })
            .when(self.host.environment == Environment::Production, |this| {
                this.child(
                    div()
                        .id("production-mark")
                        .test_support()
                        .flex_none()
                        .text_size(px(13.))
                        .text_color(theme.danger)
                        .child(t!("Боевой сервер")),
                )
            })
            .when(self.side.stale, |this| {
                this.child(
                    div()
                        .id("stale-mark")
                        .test_support()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.))
                        .text_color(theme.danger)
                        .child(t!("Файл с прежнего адреса")),
                )
            })
            .child(div().flex_1())
            .children(shell.then(|| self.pane_buttons(narrow, cx)))
            .children(shell.then(|| self.split_buttons(cx)))
    }

    fn split_buttons(&self, cx: &Context<Self>) -> impl IntoElement {
        let button = |id: &'static str, icon, label: SharedString, split, room: bool| {
            Button::new(id)
                .ghost()
                .small()
                .flex_none()
                .icon(Icon::new(icon))
                .tooltip(label.clone())
                .accessibility_label(label)
                .disabled(!room)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(TabEvent::Split(split))))
        };
        h_flex()
            .flex_none()
            .child(button(
                "split-right",
                IconName::Columns2,
                with_hint(t!("Ещё терминал справа"), "split_right", true, cx),
                Split::Right,
                self.tile.right,
            ))
            .child(button(
                "split-down",
                IconName::Rows2,
                with_hint(t!("Ещё терминал снизу"), "split_down", true, cx),
                Split::Down,
                self.tile.down,
            ))
    }

    /// The header, the pane and the status bar of this session around the
    /// terminals of its tab.
    pub fn around_grid(
        &mut self,
        grid: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let shell = matches!(self.phase, Phase::Live | Phase::Ended(_));
        v_flex()
            .id("grid")
            .flex_1()
            .min_h_0()
            .w_full()
            .child(self.header(window, cx))
            .child(self.split(shell, window, cx, grid))
            .child(self.status_bar(window, cx))
            .into_any_element()
    }

    fn end_text(&self, lost: &Option<SshError>) -> String {
        if let Some(inside) = &self.inside {
            if inside.looking.is_some() {
                return t!("Ищу контейнер «{name}»…", name = inside.name);
            }
            if let Some(note) = &inside.note {
                return note.to_string();
            }
            match (lost, &self.exit) {
                (Some(_), _) => {}
                (None, Some((_, Some(signal)))) => {
                    return t!(
                        "Оболочка в контейнере остановлена сигналом {signal}.",
                        signal = signal
                    );
                }
                (None, Some((Some(code), None))) => {
                    return t!(
                        "Оболочка в контейнере завершилась, код выхода {code}.",
                        code = code
                    );
                }
                (None, _) => return t!("Сеанс в контейнере закрыт.").to_string(),
            }
        }
        match (lost, &self.exit) {
            (Some(error), _) => format!("{}.", capitalized(&error.to_string())),
            (None, Some((_, Some(signal)))) => {
                t!("Оболочка остановлена сигналом {signal}.", signal = signal)
            }
            (None, Some((Some(code), None))) => {
                t!("Оболочка завершилась, код выхода {code}.", code = code)
            }
            (None, _) => t!("Сеанс закрыт.").to_string(),
        }
    }

    /// The connection is lost and comes back by itself.
    fn retry_bar(&self, retry: &Retry, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let text = match retry.left {
            Some(left) => t!("Связь потеряна. Подключусь через {left} с", left = left),
            None => t!("Связь потеряна. Подключаюсь…").to_string(),
        };
        h_flex()
            .id("retrying")
            .test_support()
            .aria_label(text.clone())
            .flex_none()
            .flex_wrap()
            .gap_x_3()
            .gap_y_1()
            .px_4()
            .py(px(7.))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .child(
                div()
                    .flex_none()
                    .size(px(8.))
                    .rounded_full()
                    .bg(theme.yellow),
            )
            .child(div().min_w_0().child(text))
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.5))
                    .text_color(theme.muted_foreground)
                    .child(t!("попытка {}", self.attempts)),
            )
            .child(div().flex_1())
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .child(
                        Button::new("stop-retrying")
                            .small()
                            .label(t!("Не подключаться"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.stop_retrying(cx);
                                this.focus_content(window, cx);
                            })),
                    )
                    .child(
                        Button::new("reconnect")
                            .primary()
                            .small()
                            .label(t!("Подключиться сейчас"))
                            .disabled(retry.left.is_none())
                            .on_click(cx.listener(|this, _, window, cx| match this.moved() {
                                true => this.start(window, cx),
                                false => this.hurry(window, cx),
                            })),
                    ),
            )
    }

    fn end_bar(&self, lost: &Option<SshError>, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let text = self.end_text(lost);
        let looking = self.inside.as_ref().map(|inside| inside.looking.is_some());
        h_flex()
            .id("ended")
            .test_support()
            .flex_none()
            .gap_3()
            .px_4()
            .py(px(7.))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.sidebar)
            .child(
                Icon::new(IconName::CircleAlert)
                    .size(px(16.))
                    .text_color(if lost.is_some() {
                        theme.danger
                    } else {
                        theme.muted_foreground
                    }),
            )
            .aria_label(text.clone())
            .child(div().flex_1().min_w_0().child(text))
            .when(lost.is_some(), |this| {
                this.child(self.log_button(cx).flex_none().small())
            })
            .child(match looking {
                Some(looking) => Button::new("enter-again")
                    .primary()
                    .flex_none()
                    .small()
                    .label(t!("Войти снова"))
                    .disabled(looking)
                    .on_click(cx.listener(|this, _, window, cx| this.enter_again(window, cx))),
                None => Button::new("reconnect")
                    .primary()
                    .flex_none()
                    .small()
                    .label(t!("Подключиться снова"))
                    .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
            })
    }

    fn status_bar(&self, window: &Window, cx: &App) -> impl IntoElement {
        let theme = cx.theme();
        let state = match (&self.phase, self.connected_at) {
            (Phase::Live, Some(since)) => t!("Подключён {}", lasted(since.elapsed())),
            (Phase::Ended(_), _) => t!("Отключён").to_string(),
            _ => String::new(),
        };
        let width = window.viewport_size().width;
        let wide = width > px(800.);
        // What the server is and does says nothing of a container.
        let host = self.inside.is_none();
        let measured = host && self.look.stats && self.is_live() && !self.stats.is_empty();
        // The shortcuts give way to the server's numbers.
        let hints = width > px(if measured { 1160. } else { 800. });
        h_flex()
            .id("session-status")
            .test_support()
            .flex_none()
            .h(px(26.))
            .px_4()
            .gap(px(18.))
            .border_t_1()
            .border_color(theme.border)
            .text_size(px(12.5))
            .text_color(theme.muted_foreground)
            .child(div().flex_none().child(state))
            .children(
                self.host
                    .os
                    .as_ref()
                    .filter(|_| wide && host)
                    .map(|os| div().min_w_0().truncate().child(os.name.clone())),
            )
            .when(measured, |this| this.children(self.stats.view(wide, cx)))
            .when(host && self.side.tunnels > 0, |this| {
                this.child(
                    div()
                        .id("status-tunnels")
                        .test_support()
                        .flex_none()
                        .child(t!("Туннелей: {}", self.side.tunnels)),
                )
            })
            .child(div().flex_1())
            .when(hints, |this| {
                this.children(
                    [
                        ("copy", t!("копировать")),
                        ("find", t!("найти")),
                        ("quick_open", t!("перейти")),
                    ]
                    .into_iter()
                    .filter_map(|(id, what)| Some(format!("{} {what}", hint(id, true, cx)?))),
                )
            })
    }

    /// The stripes beside the commands and what became of them.
    fn command_blocks(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        if !self.linked.blocks || self.inside.is_some() {
            return Vec::new();
        }
        let theme = cx.theme();
        let terminal = self.terminal.read(cx);
        let at_prompt = self.is_live() && terminal.at_prompt();
        let mut found = Vec::new();
        for place in terminal.blocks() {
            let id = place.block.id;
            let (color, bad) = match place.block.state {
                BlockState::Running => (theme.muted_foreground, false),
                BlockState::Done { code, .. } => match code.unwrap_or(0) {
                    0 => (theme.success, false),
                    _ => (theme.danger, true),
                },
            };
            found.push(
                div()
                    .id(SharedString::from(format!("block-{id}")))
                    .test_support()
                    .absolute()
                    .left(px(3.))
                    .top(place.top + px(1.))
                    .w(px(3.))
                    .h(place.height - px(2.))
                    .rounded(px(1.5))
                    .bg(color)
                    .into_any_element(),
            );
            let (BlockState::Done { code, took }, Some((top, free))) =
                (place.block.state, place.head)
            else {
                continue;
            };
            let result = block_result(code, took);
            // About what the text takes; there is no room for more than that.
            let wide = |text: &str| px(text.chars().count() as f32 * 7.5 + 16.);
            let short = wide(&result);
            if free < short {
                continue;
            }
            let buttons = bad && free >= short + px(if at_prompt { 190. } else { 100. });
            let action = |id: String, label: &'static str| {
                div()
                    .id(SharedString::from(id))
                    .test_support()
                    .role(Role::Button)
                    .aria_label(label)
                    .cursor_pointer()
                    .hover(|this| this.underline())
                    .child(label)
            };
            found.push(
                h_flex()
                    .id(SharedString::from(format!("block-result-{id}")))
                    .test_support()
                    .aria_label(result.clone())
                    .absolute()
                    .right(px(14.))
                    .top(top)
                    .h(place.row_height)
                    .gap(px(5.))
                    .text_size(px(12.))
                    .text_color(if bad { color } else { theme.muted_foreground })
                    .child(result)
                    .when(buttons, |this| {
                        this.occlude()
                            .child("·")
                            .child(
                                action(format!("block-copy-{id}"), t!("Копировать")).on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        this.copy_block(id, window, cx)
                                    }),
                                ),
                            )
                            .when(at_prompt, |this| {
                                this.child("·").child(
                                    action(format!("block-again-{id}"), t!("Повторить")).on_click(
                                        cx.listener(move |this, _, window, cx| {
                                            this.repeat_block(id, window, cx)
                                        }),
                                    ),
                                )
                            })
                    })
                    .into_any_element(),
            );
        }
        found
    }

    fn copy_block(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((command, output)) = self.terminal.read(cx).block_text(id) {
            let text = format!("{command}\n{output}").trim_end().to_string();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        self.focus_content(window, cx);
    }

    /// Puts the command on the prompt; Enter stays with the person.
    fn repeat_block(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((command, _)) = self.terminal.read(cx).block_text(id) {
            let text = paste_text(&command);
            self.terminal
                .update(cx, |terminal, cx| terminal.paste_text(&text, cx));
        }
        self.focus_content(window, cx);
    }

    /// What can be done with the selected text, right beside it.
    fn selection_bar(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.active || self.menu.is_some() {
            return None;
        }
        let bar = size(px(238.), px(36.));
        let at = self.terminal.read(cx).beside_selection(bar)?;
        let theme = cx.theme();
        let bar = h_flex()
            .id("selection-bar")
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
                Button::new("selection-copy")
                    .small()
                    .label(t!("Копировать"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.terminal.update(cx, |terminal, cx| {
                            terminal.copy(cx);
                            terminal.clear_selection(cx);
                        });
                        this.focus_content(window, cx);
                    })),
            )
            .child(
                Button::new("selection-ask")
                    .small()
                    .primary()
                    .label(t!("Спросить агента"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        let terminal = this.terminal.read(cx);
                        let focus = terminal.focus_handle(cx);
                        if let Some(text) = terminal.selection_text() {
                            open_ask(&text, focus, window, cx);
                        }
                    })),
            );
        Some(bar.into_any_element())
    }

    /// The editor or the log when it is shown, the terminal otherwise.
    fn main_area(&self, cx: &Context<Self>) -> AnyElement {
        if let Some(view) = self.side.container.clone() {
            return div()
                .id("container-log")
                .test_support()
                .flex_1()
                .min_w_0()
                .child(view)
                .into_any_element();
        }
        let editor = self.side.editor.clone().map(|view| ("editor", view.into()));
        let log = self.side.log.clone().map(|view| ("log", view.into()));
        let file: Option<(&'static str, AnyView)> = editor.or(log);
        if let Some((id, view)) = file.filter(|_| self.side.file_shown) {
            return div()
                .id(id)
                .test_support()
                .flex_1()
                .min_w_0()
                .child(view)
                .into_any_element();
        }
        div()
            .id("terminal")
            .test_support()
            .relative()
            .flex_1()
            .min_w_0()
            .bg(rgba_color(self.look.theme.background))
            .child(self.terminal.clone())
            .children(self.command_blocks(cx))
            .children(self.selection_bar(cx))
            .when(self.search_open, |this| {
                this.child(search_bar(
                    &self.search,
                    self.found,
                    t!("Найти в терминале"),
                    Self::search_step,
                    Self::close_search,
                    cx,
                ))
            })
            .children(
                self.menu
                    .as_ref()
                    .filter(|_| self.active)
                    .map(|(at, menu, _)| {
                        deferred(
                            anchored()
                                .position(*at)
                                .snap_to_window_with_margin(px(8.))
                                .child(menu.clone()),
                        )
                        .with_priority(1)
                    }),
            )
            .into_any_element()
    }

    fn session_view(
        &self,
        lost: Option<&Option<SshError>>,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .size_full()
            .when(!self.tile.beside, |this| {
                this.child(self.header(window, cx))
            })
            .children(lost.map(|lost| match &self.retry {
                Some(retry) => self.retry_bar(retry, cx).into_any_element(),
                None => self.end_bar(lost, cx).into_any_element(),
            }))
            .when(
                matches!(lost, Some(Some(_))) && self.retry.is_none() && self.log_open,
                |this| {
                    this.child(
                        div()
                            .id("ended-log")
                            .flex_none()
                            .max_h(px(220.))
                            .overflow_y_scroll()
                            .px_4()
                            .pb_4()
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .child(self.log_view(cx)),
                    )
                },
            )
            .child(self.split(!self.tile.beside, window, cx, self.main_area(cx)))
            .when(!self.tile.beside, |this| {
                this.child(self.status_bar(window, cx))
            })
    }
}

/// The search over a terminal or a log, in the corner of its screen.
pub(crate) fn search_bar<V: 'static>(
    input: &Entity<InputState>,
    found: SearchStatus,
    placeholder: &'static str,
    step_to: fn(&mut V, bool, &mut Context<V>),
    close: fn(&mut V, &mut Window, &mut Context<V>),
    cx: &Context<V>,
) -> impl IntoElement + use<V> {
    let theme = cx.theme();
    let count = match (found.current, found.total) {
        (_, 0) if input.read(cx).value().is_empty() => String::new(),
        (_, 0) => t!("нет").to_string(),
        (Some(at), total) => t!("{at} из {total}", at = at, total = total),
        (None, total) => total.to_string(),
    };
    let step = |id: &'static str, icon: IconName, label: &'static str, forward: bool| {
        Button::new(id)
            .ghost()
            .small()
            .icon(icon)
            .tooltip(label)
            .accessibility_label(label)
            .on_click(cx.listener(move |this, _, _, cx| step_to(this, forward, cx)))
    };
    h_flex()
        .id("search-bar")
        .absolute()
        .top_2()
        .right(px(20.))
        .gap_1()
        .p_1()
        .rounded(theme.radius)
        .bg(theme.popover)
        .border_1()
        .border_color(theme.border)
        .shadow_md()
        .capture_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            let key = &event.keystroke;
            match key.key.as_str() {
                "escape" => close(this, window, cx),
                "enter" if key.modifiers.shift => step_to(this, false, cx),
                _ => return,
            }
            cx.stop_propagation();
        }))
        .child(
            div().w(px(210.)).child(
                Input::new(input)
                    .id("terminal-search")
                    .small()
                    .aria_label(placeholder),
            ),
        )
        .child(
            div()
                .id("search-count")
                .test_support()
                .flex_none()
                .min_w(px(56.))
                .px_1()
                .text_size(px(12.5))
                .text_color(theme.muted_foreground)
                .child(count),
        )
        .child(step(
            "search-prev",
            IconName::ChevronUp,
            t!("Предыдущее, Shift+Enter"),
            false,
        ))
        .child(step(
            "search-next",
            IconName::ChevronDown,
            t!("Следующее, Enter"),
            true,
        ))
        .child(
            Button::new("search-close")
                .ghost()
                .small()
                .icon(IconName::X)
                .tooltip(t!("Закрыть, Esc"))
                .accessibility_label(t!("Закрыть поиск"))
                .on_click(cx.listener(move |this, _, window, cx| close(this, window, cx))),
        )
}

fn rgba_color(color: Rgba) -> Hsla {
    color.into()
}

fn lasted(time: Duration) -> String {
    let minutes = time.as_secs() / 60;
    match (minutes / 60, minutes % 60) {
        (0, 0) => t!("меньше минуты").to_string(),
        (0, minutes) => t!("{minutes} мин", minutes = minutes),
        (hours, 0) => t!("{hours} ч", hours = hours),
        (hours, minutes) => t!("{hours} ч {minutes} мин", hours = hours, minutes = minutes),
    }
}

impl Focusable for SessionTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SessionTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.phase {
            Phase::Connecting | Phase::Failed(_) => self.connect_view(cx).into_any_element(),
            Phase::Live => self.session_view(None, window, cx).into_any_element(),
            Phase::Ended(lost) => self.session_view(Some(lost), window, cx).into_any_element(),
        };
        div()
            .id("session-tab")
            .track_focus(&self.focus)
            .flex_1()
            .min_h_0()
            .w_full()
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::{lasted, program_of, spent};
    use std::time::Duration;

    #[test]
    fn time_connected_reads_naturally() {
        assert_eq!(lasted(Duration::from_secs(40)), "меньше минуты");
        assert_eq!(lasted(Duration::from_secs(14 * 60 + 5)), "14 мин");
        assert_eq!(lasted(Duration::from_secs(2 * 3600)), "2 ч");
        assert_eq!(lasted(Duration::from_secs(3 * 3600 + 120)), "3 ч 2 мин");
    }

    #[test]
    fn only_the_program_is_told() {
        let name = |command: &str| program_of(command);
        assert_eq!(name("npm run build").as_deref(), Some("npm"));
        assert_eq!(
            name("KEY=s3cret sudo /usr/bin/make all").as_deref(),
            Some("make")
        );
        assert_eq!(name("./deploy.sh s3cret").as_deref(), Some("deploy.sh"));
        assert_eq!(name("KEY='one s3cret two' make"), None);
        assert_eq!(name("KEY=one\\ s3cret make"), None);
        assert_eq!(name("sudo -p s3cret make"), None);
        assert_eq!(name("$(cat secret)"), None);
        assert_eq!(name(""), None);
    }

    #[test]
    fn times_read_naturally() {
        let time = |ms| spent(Duration::from_millis(ms));
        assert_eq!(time(2_400), "2,4 с");
        assert_eq!(time(42_000), "42 с");
        assert_eq!(time(252_000), "4 мин 12 с");
        assert_eq!(time(7_500_000), "2 ч 5 мин");
    }
}
