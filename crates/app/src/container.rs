//! A terminal inside a container: the question before it on a production
//! server, the way in and back in, and the words when there is no shell.

use crate::{
    app::Boxfish,
    grid::Split,
    session::{Phase, SessionTab, TabEvent},
};
use boxfish_core::{
    model::Environment,
    ssh::{
        self, Container, ContainerId, ContainerState, DockerError, ExecFailure, Session,
        exec_command,
    },
};
use gpui_kit::*;
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
    time::Instant,
};

/// What a session inside a container knows about it.
pub struct Inside {
    pub name: String,
    /// The one to enter, or entered last.
    pub id: ContainerId,
    /// The person agreed to enter `id`: it is not looked up and asked about.
    pub approved: bool,
    /// The one of the shell before this one.
    pub(crate) last: Option<ContainerId>,
    /// Why there is no shell, in words for the person.
    pub(crate) note: Option<SharedString>,
    /// The list is being asked where the container is now.
    pub(crate) looking: Option<Task<()>>,
    /// Identifies the question; only the question and its answer own the connection.
    pub(crate) pending: Option<Weak<Session>>,
}

impl Inside {
    pub fn new(name: String, id: ContainerId) -> Self {
        Self {
            name,
            id,
            approved: true,
            last: None,
            note: None,
            looking: None,
            pending: None,
        }
    }
}

/// Where the terminal of a container goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Tab,
    /// Beside the session with this id.
    Split(Split, EntityId),
    /// Back into the session that asks.
    Again,
}

/// A wish to get into a container that the person has agreed to.
#[derive(Debug, Clone)]
pub struct Entry {
    pub id: ContainerId,
    pub name: String,
    pub place: Place,
    /// The shell of the tab it was asked on.
    since: Option<Instant>,
    /// Keeps this attempt connected until the question or owner check ends.
    pending: Option<Rc<Session>>,
}

/// Why there is no shell.
pub fn words(failure: &ExecFailure, name: &str) -> SharedString {
    match failure {
        ExecFailure::NoShell => t!(
            "В контейнере «{name}» нет оболочки (ни bash, ни sh). Так бывает у образов distroless.",
            name = name
        ),
        ExecFailure::Gone => t!("Контейнера «{name}» на сервере больше нет.", name = name),
        ExecFailure::NotRunning => t!("Контейнер «{name}» не работает.", name = name),
        ExecFailure::Docker(error) => docker_words(error, name),
    }
    .into()
}

fn docker_words(error: &DockerError, name: &str) -> String {
    let why = match error {
        DockerError::NotInstalled => t!("Docker не найден").to_string(),
        DockerError::Denied => t!("Нет прав на Docker").to_string(),
        DockerError::Down => t!("Docker не запущен").to_string(),
        DockerError::Failed(words) => words.clone(),
    };
    t!("Не удалось войти в «{name}»: {why}", name = name, why = why)
}

/// The question before a shell on a production server, with the exact command.
fn ask(
    name: &str,
    id: &ContainerId,
    host: &str,
    run: impl Fn(&mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    boxfish_tools::confirm_primary(
        t!("Войти в контейнер {name}?", name = name),
        boxfish_tools::command_body(
            "container-confirm-command",
            t!(
                "Это боевой сервер {host}. Команды внутри контейнера выполнятся сразу.",
                host = host
            )
            .into(),
            exec_command(id).into(),
            true,
        ),
        ("container-confirm", t!("Войти")),
        std::rc::Rc::new(move |_, cx| run(cx)),
        window,
        cx,
    );
}

impl SessionTab {
    /// "shop-api · shop" for a container, the host's name otherwise.
    pub fn title(&self) -> String {
        match &self.inside {
            Some(inside) => format!("{} · {}", inside.name, self.host.name),
            None => self.host.name.clone(),
        }
    }

    /// The person wants a shell in this container of the tab's server.
    pub fn ask_enter(
        &mut self,
        id: ContainerId,
        name: String,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entry = Entry {
            id,
            name,
            place,
            since: self.connected_since(),
            pending: None,
        };
        if self.host.environment != Environment::Production {
            return cx.emit(TabEvent::Enter(entry));
        }
        let tab = cx.entity().downgrade();
        let (name, id) = (entry.name.clone(), entry.id.clone());
        ask(
            &name,
            &id,
            &self.host.name,
            move |cx| {
                let entry = entry.clone();
                let _ = tab.update(cx, |_, cx| cx.emit(TabEvent::Enter(entry)));
            },
            window,
            cx,
        );
    }

    /// Whether what was asked about still holds: the same shell of the same
    /// server.
    pub(crate) fn may_enter(&self, entry: &Entry) -> bool {
        self.is_live() && self.connected_since() == entry.since && !self.moved()
    }

    /// The connection is there: in, or first find out where to.
    pub(crate) fn enter(&mut self, session: Session, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inside) = &mut self.inside else {
            return;
        };
        inside.note = None;
        inside.pending = None;
        if inside.approved {
            return self.open_inside(session, window, cx);
        }
        // What the shell before printed is shown while the list is asked.
        self.phase = Phase::Ended(None);
        let name = inside.name.clone();
        inside.looking = Some(cx.spawn_in(window, async move |this, cx| {
            let found = session.containers().await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.found_again(session, &name, found, window, cx)
            });
        }));
        cx.emit(TabEvent::Changed);
        cx.notify();
    }

    fn found_again(
        &mut self,
        session: Session,
        name: &str,
        found: Result<Result<Vec<Container>, DockerError>, ssh::SshError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host = self.host.name.clone();
        let production = self.host.environment == Environment::Production;
        let Some(inside) = &mut self.inside else {
            return;
        };
        inside.looking = None;
        cx.notify();
        let list = match found {
            Ok(Ok(list)) => list,
            Ok(Err(error)) => {
                inside.note = Some(docker_words(&error, name).into());
                return;
            }
            Err(error) => {
                let why = crate::app::capitalized(&error.to_string());
                inside.note =
                    Some(t!("Не удалось войти в «{name}»: {why}", name = name, why = why).into());
                return;
            }
        };
        let Some(container) = list.into_iter().find(|c| c.name == name) else {
            inside.note = Some(words(&ExecFailure::Gone, name));
            return;
        };
        if container.state != ContainerState::Running {
            inside.note = Some(words(&ExecFailure::NotRunning, name));
            return;
        }
        inside.id = container.id.clone();
        if !production {
            inside.approved = true;
            return self.open_inside(session, window, cx);
        }
        let pending = Rc::new(session);
        inside.pending = Some(Rc::downgrade(&pending));
        let tab = cx.entity().downgrade();
        let entry = Entry {
            id: container.id.clone(),
            name: name.to_string(),
            place: Place::Again,
            since: self.connected_since(),
            pending: Some(pending),
        };
        // A closing dialog can retain its callback during the exit animation.
        // Transfer the entry once so that callback no longer owns the connection.
        let entry = RefCell::new(Some(entry));
        ask(
            name,
            &container.id,
            &host,
            move |cx| {
                if let Some(entry) = entry.borrow_mut().take() {
                    let _ = tab.update(cx, |_, cx| cx.emit(TabEvent::Enter(entry)));
                }
            },
            window,
            cx,
        );
    }

    fn open_inside(&mut self, session: Session, window: &mut Window, cx: &mut Context<Self>) {
        let Some(inside) = &self.inside else {
            return;
        };
        self.stage = ssh::Stage::Terminal;
        self.exit = None;
        let opening = session.open_container_shell(self.pty_size(cx), &inside.id);
        self.originals = Some(session.originals());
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
        cx.notify();
    }

    /// The button under an ended shell. The container is found by its name
    /// again: it may have been made anew.
    pub fn enter_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let moved = self.moved();
        let Some(inside) = &mut self.inside else {
            return;
        };
        if inside.looking.is_some() {
            return;
        }
        if moved {
            // A container of that name there is another one.
            inside.note = Some(
                t!("Хост теперь ведёт на другой адрес. Открой терминал контейнера заново.").into(),
            );
            return cx.notify();
        }
        inside.approved = false;
        match ssh::active_for(&self.host) {
            Some(session) => self.enter(session, window, cx),
            None => self.start(window, cx),
        }
    }

    /// The person agreed to the command with the container found anew.
    pub(crate) fn enter_approved(
        &mut self,
        entry: Entry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cannot_enter = self.moved() || self.is_live();
        let Some(inside) = &mut self.inside else {
            return;
        };
        let matches = inside
            .pending
            .as_ref()
            .zip(entry.pending.as_ref())
            .is_some_and(|(waiting, answer)| waiting.ptr_eq(&Rc::downgrade(answer)));
        if !matches {
            // A late answer must neither enter nor release a newer attempt.
            return;
        }
        inside.pending = None;
        if cannot_enter {
            return;
        }
        inside.id = entry.id;
        let session = entry
            .pending
            .filter(|session| session.is_alive())
            .map(|session| session.as_ref().clone());
        // A broken connection needs a new lookup and agreement, too.
        inside.approved = session.is_some();
        match session {
            Some(session) => self.enter(session, window, cx),
            None => self.start(window, cx),
        }
    }
}

impl Boxfish {
    /// Does what a tab's person agreed to.
    pub(crate) fn enter_container(
        &mut self,
        tab: &Entity<SessionTab>,
        entry: Entry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Closed while the person was being confirmed.
        if !self.tabs.contains(tab) {
            return;
        }
        if entry.place == Place::Again {
            return tab.update(cx, |tab, cx| tab.enter_approved(entry, window, cx));
        }
        if !tab.read(cx).may_enter(&entry) {
            let why = t!("терминал за это время переподключился");
            let text = t!(
                "Не выполнено для «{name}»: {why}.",
                name = entry.name,
                why = why
            );
            self.problem = Some(text.into());
            return cx.notify();
        }
        let host = tab.read(cx).host.id.clone();
        let split = match entry.place {
            Place::Split(split, beside) => {
                // The split goes where it was asked for.
                let at = self.tabs.iter().position(|tab| tab.entity_id() == beside);
                if at.is_some() && self.current != at {
                    self.show_tab(at, window, cx);
                }
                at.map(|_| split)
            }
            _ => None,
        };
        let inside = Inside::new(entry.name, entry.id);
        self.open_session(&host, split, Some(inside), window, cx);
    }

    /// The running containers of the server on the screen, as some live tab
    /// last saw them, and that tab. Nothing is asked of the server for this.
    pub(crate) fn known_containers(
        &self,
        cx: &App,
    ) -> Option<(Entity<SessionTab>, Vec<Container>)> {
        let current = self.current_tab()?.read(cx);
        let host = self.store.as_ref()?.host(&current.host.id)?;
        self.current_tab()
            .into_iter()
            .chain(&self.tabs)
            .find_map(|tab| {
                let state = tab.read(cx);
                let session = state.session().filter(|_| state.is_live())?;
                if !session.matches(host) || state.moved() {
                    return None;
                }
                let list = state.side.docker.as_ref()?.read(cx).list()?;
                let running = list
                    .iter()
                    .filter(|c| c.state == ContainerState::Running)
                    .cloned()
                    .collect();
                Some((tab.clone(), running))
            })
    }
}
