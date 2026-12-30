//! "Подтверждать, что это ты": Touch ID, Apple Watch or the password of the
//! Mac before actions on production hosts.
//!
//! It stops a stray click and somebody at an unlocked Mac, not a program of
//! the same user: `settings.json` is a plain file. Anything but a clear "yes"
//! of the system means no.

use crate::{
    app::Boxfish, container::Entry, docker::DockerRequest, recent::cut, session::SessionTab,
};
use block2::RcBlock;
use boxfish_agents::{Allow, same_host};
use boxfish_core::model::{Environment, Host, HostId};
use boxfish_mcp::{Action as AgentAction, term_text};
use boxfish_tools::run_bytes;
use futures::channel::oneshot;
use gpui_kit::*;
use objc2::{
    MainThreadMarker, Message as _,
    rc::Retained,
    runtime::{AnyObject, Bool, NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSApplicationDidResignActiveNotification, NSWorkspace, NSWorkspaceDidWakeNotification,
    NSWorkspaceScreensDidSleepNotification, NSWorkspaceSessionDidResignActiveNotification,
    NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSError, NSNotification, NSNotificationCenter, NSString,
};
use objc2_local_authentication::{LAContext, LAError, LAPolicy};
use std::{
    any::Any,
    ptr::NonNull,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
    },
    time::{Duration, Instant},
};

/// How long one "yes" is enough for the person's own snippets.
pub const FRESH: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Cancelled,
    /// A wrong finger or password.
    Failed,
    NoPassword,
    /// The system closed the question: sleep, a locked screen.
    Interrupted,
    Unavailable,
    /// Another question is on the screen.
    Busy,
}

impl Refusal {
    pub fn text(self) -> &'static str {
        match self {
            Self::Cancelled => t!("подтверждение отменено"),
            Self::Failed => t!("macOS не подтвердила, что это ты"),
            Self::NoPassword => t!("у этого Mac нет пароля, подтвердить нечем"),
            Self::Interrupted => t!("macOS прервала подтверждение"),
            Self::Unavailable => t!("macOS не смогла спросить подтверждение"),
            Self::Busy => t!("сначала ответь на уже открытый вопрос macOS"),
        }
    }
}

pub type Answer = Result<(), Refusal>;

/// Carries the answer back from whatever thread it comes on. While it exists,
/// no other question is asked; dropped without an answer, it means no.
pub struct Reply {
    send: Option<oneshot::Sender<Answer>>,
    asking: Arc<AtomicBool>,
}

impl Reply {
    pub fn answer(mut self, answer: Answer) {
        self.asking.store(false, SeqCst);
        if let Some(send) = self.send.take() {
            let _ = send.send(answer);
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        // After an answer the flag may already belong to the next question.
        if self.send.is_some() {
            self.asking.store(false, SeqCst);
        }
    }
}

/// A way to ask. The tests bring their own.
pub trait Method {
    /// Asks and returns at once. Dropping what it returns calls the question
    /// off.
    fn ask(&self, what: &str, reply: Reply) -> Box<dyn Any>;
}

/// Asks nobody: what the tests get until they say otherwise.
struct Nobody;

impl Method for Nobody {
    fn ask(&self, _: &str, _: Reply) -> Box<dyn Any> {
        Box::new(())
    }
}

/// The question of macOS.
struct System;

/// Goes off the screen when dropped.
struct Question(Retained<LAContext>);

impl Drop for Question {
    fn drop(&mut self) {
        // SAFETY: may be called at any time; nothing uses the context after.
        unsafe { self.0.invalidate() };
    }
}

fn refusal(error: Option<&NSError>) -> Refusal {
    match error.map(|error| LAError(error.code())) {
        Some(LAError::UserCancel | LAError::UserFallback) => Refusal::Cancelled,
        Some(LAError::AuthenticationFailed) => Refusal::Failed,
        Some(LAError::PasscodeNotSet) => Refusal::NoPassword,
        Some(LAError::SystemCancel | LAError::AppCancel) => Refusal::Interrupted,
        _ => Refusal::Unavailable,
    }
}

impl Method for System {
    fn ask(&self, what: &str, reply: Reply) -> Box<dyn Any> {
        let reply = Mutex::new(Some(reply));
        let block = RcBlock::new(move |yes: Bool, error: *mut NSError| {
            let answer = match yes.as_bool() {
                true => Ok(()),
                // SAFETY: null, or an error that lives as long as this call.
                false => Err(refusal(unsafe { error.as_ref() })),
            };
            if let Some(reply) = reply.lock().unwrap().take() {
                reply.answer(answer);
            }
        });
        // A new context every time: an old one remembers its "yes".
        // SAFETY: the text is not empty, which this call insists on. The block
        // comes back on another thread and holds only what may be sent there.
        let context = unsafe {
            let context = LAContext::new();
            context.evaluatePolicy_localizedReason_reply(
                LAPolicy::DeviceOwnerAuthentication,
                &NSString::from_str(what),
                &block,
            );
            context
        };
        Box::new(Question(context))
    }
}

/// Counts the moments after which somebody else may be at the Mac.
struct Watch(Vec<(Retained<NSNotificationCenter>, Observer)>);

type Observer = Retained<ProtocolObject<dyn NSObjectProtocol>>;

impl Watch {
    fn new(breaks: &Arc<AtomicU64>, asking: &Arc<AtomicBool>) -> Self {
        let mut watch = Self(Vec::new());
        let system = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: constants of AppKit.
        let names = unsafe {
            [
                NSWorkspaceWillSleepNotification,
                NSWorkspaceDidWakeNotification,
                NSWorkspaceScreensDidSleepNotification,
                NSWorkspaceSessionDidResignActiveNotification,
            ]
        };
        for name in names {
            let breaks = breaks.clone();
            watch.on(&system, name, move || {
                breaks.fetch_add(1, SeqCst);
            });
        }
        // Everybody relies on this one, but Apple never documented it. So
        // leaving Boxfish counts as well: a locked screen takes it from the
        // front.
        let others = NSDistributedNotificationCenter::defaultCenter();
        let locked = NSString::from_str("com.apple.screenIsLocked");
        let counted = breaks.clone();
        watch.on(&others, &locked, move || {
            counted.fetch_add(1, SeqCst);
        });
        let (breaks, asking) = (breaks.clone(), asking.clone());
        // SAFETY: a constant of AppKit.
        let left = unsafe { NSApplicationDidResignActiveNotification };
        watch.on(&NSNotificationCenter::defaultCenter(), left, move || {
            // The question itself may take Boxfish from the front.
            if !asking.load(SeqCst) {
                breaks.fetch_add(1, SeqCst);
            }
        });
        watch
    }

    fn on(
        &mut self,
        center: &NSNotificationCenter,
        name: &NSString,
        run: impl Fn() + Send + Sync + 'static,
    ) {
        let block = RcBlock::new(move |_: NonNull<NSNotification>| run());
        // SAFETY: any sender, no queue, and the block may run on any thread.
        let observer = unsafe {
            center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block)
        };
        self.0.push((center.retain(), observer));
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        for (center, observer) in &self.0 {
            let observer: &AnyObject = observer.as_ref();
            // SAFETY: what `addObserverForName` of this center returned.
            unsafe { center.removeObserver(observer) };
        }
    }
}

/// Knows how to ask and when the person last said yes. Nothing of it is saved.
pub struct Person {
    pub method: Rc<dyn Method>,
    asking: Arc<AtomicBool>,
    /// Grows when the Mac may have been left.
    breaks: Arc<AtomicU64>,
    /// The last "yes" to a snippet, and `breaks` when it was asked for.
    fresh: Option<(Instant, u64)>,
    _watch: Option<Watch>,
}

impl Person {
    pub fn new() -> Self {
        let (asking, breaks) = <(Arc<AtomicBool>, Arc<AtomicU64>)>::default();
        // There is no AppKit off the main thread, as in tests.
        let watch = MainThreadMarker::new().map(|_| Watch::new(&breaks, &asking));
        Self {
            method: match cfg!(test) {
                true => Rc::new(Nobody),
                false => Rc::new(System),
            },
            asking,
            breaks,
            fresh: None,
            _watch: watch,
        }
    }

    /// `what` ends the sentence "Boxfish is trying to…".
    pub fn ask(&mut self, what: &str, cx: &mut Context<Self>) -> Task<Answer> {
        if self.asking.swap(true, SeqCst) {
            return Task::ready(Err(Refusal::Busy));
        }
        let (send, answer) = oneshot::channel();
        let reply = Reply {
            send: Some(send),
            asking: self.asking.clone(),
        };
        let question = self.method.ask(what, reply);
        cx.spawn(async move |this, cx| {
            let answer = answer.await.unwrap_or(Err(Refusal::Unavailable));
            drop(question);
            if answer.is_err() {
                let _ = this.update(cx, |this, _| this.forget());
            }
            answer
        })
    }

    /// The same, but one "yes" lasts for [`FRESH`]. Only for the person's own
    /// snippets.
    pub fn ask_at_times(&mut self, what: &str, cx: &mut Context<Self>) -> Task<Answer> {
        let breaks = self.breaks.load(SeqCst);
        let now = cx.background_executor().now();
        if self
            .fresh
            .is_some_and(|(at, then)| then == breaks && now.saturating_duration_since(at) < FRESH)
        {
            return Task::ready(Ok(()));
        }
        let question = self.ask(what, cx);
        cx.spawn(async move |this, cx| {
            let answer = question.await;
            if answer.is_ok() {
                let now = cx.background_executor().now();
                let _ = this.update(cx, |this, _| this.fresh = Some((now, breaks)));
            }
            answer
        })
    }

    pub fn forget(&mut self) {
        self.fresh = None;
    }

    #[cfg(test)]
    pub fn left(&self) {
        self.breaks.fetch_add(1, SeqCst);
    }
}

/// A host in the question of the system: its name is short and on one line.
fn named(host: &str) -> String {
    let line: Vec<&str> = host.split_whitespace().collect();
    t!("«{}»", cut(&line.join(" ")))
}

fn agent_wants(action: AgentAction) -> &'static str {
    match action {
        AgentAction::RunCommand => t!("выполнить команду"),
        AgentAction::ListDir => t!("показать папку"),
        AgentAction::ReadFile => t!("прочитать файл"),
        AgentAction::WriteFile => t!("записать файл"),
        AgentAction::ReadTerminal => t!("прочитать терминал"),
        AgentAction::ServerInfo => t!("узнать сведения о сервере"),
        AgentAction::DockerList => t!("посмотреть список контейнеров"),
        AgentAction::DockerLogs => t!("прочитать логи контейнера"),
        AgentAction::DockerStart => t!("запустить контейнер"),
        AgentAction::DockerStop => t!("остановить контейнер"),
        AgentAction::DockerRestart => t!("перезапустить контейнер"),
    }
}

/// A sentence about a host.
type Text = fn(&str) -> String;

// What the question of macOS says. In English it goes on after "Boxfish is
// trying to".

fn agent_may(what: Allow, host: &str) -> String {
    match what {
        Allow::Once(action) => t!(
            "разрешить агенту {} на боевом сервере {}",
            agent_wants(action),
            host
        ),
        Allow::ForTime(term) => t!(
            "дать агенту на {term} полный доступ без вопросов к боевому серверу {host}",
            term = term_text(term),
            host = host
        ),
    }
}

fn switching(on: bool) -> &'static str {
    match on {
        true => t!("включить подтверждение на боевых серверах"),
        false => t!("выключить подтверждение на боевых серверах"),
    }
}

fn unmarking(host: &str) -> String {
    t!("снять отметку «Боевой» с хоста {name}", name = host)
}

fn running(host: &str) -> String {
    t!("выполнить сниппет на боевом сервере {}", host)
}

fn managing(host: &str) -> String {
    t!("управлять контейнерами на боевом сервере {}", host)
}

fn entering(host: &str) -> String {
    t!("войти в контейнер на боевом сервере {}", host)
}

/// What the window says when there was no way through to Docker.
fn not_managed(host: &str) -> String {
    t!("Команда Docker не выполнена на «{}»", host)
}

/// The same for a shell in a container.
fn not_entered(host: &str) -> String {
    t!("Вход в контейнер не выполнен на «{}»", host)
}

impl Boxfish {
    pub fn confirms_person(&self) -> bool {
        let store = self.store.as_ref();
        store.is_some_and(|store| store.settings.confirm_person)
    }

    /// Actions on this host wait for the person to be confirmed.
    pub fn is_guarded(&self, host_id: &str) -> bool {
        let host = self.store.as_ref().and_then(|store| store.host(host_id));
        self.confirms_person()
            && host.is_some_and(|host| host.environment == Environment::Production)
    }

    /// The same for a tab. It stays on its server when the host is deleted from
    /// the list, and so does the mark it had.
    pub fn is_guarded_tab(&self, tab: &Entity<SessionTab>, cx: &App) -> bool {
        self.confirms_person() && tab.read(cx).host.environment == Environment::Production
    }

    /// Gives the agents their way to ask.
    pub fn guard_agents(&mut self, cx: &mut Context<Self>) {
        let (person, on) = (self.person.clone(), self.confirms_person());
        self.agents.update(cx, |agents, _| {
            agents.require_person(on);
            agents.set_confirm(move |what, host, cx| {
                let what = agent_may(what, &named(host));
                let question = person.update(cx, |person, cx| person.ask(&what, cx));
                cx.spawn(async move |_| question.await.map_err(|refusal| refusal.text().into()))
            });
        });
    }

    fn refused(&mut self, what: String, refusal: Refusal, cx: &mut Context<Self>) {
        self.problem = Some(format!("{what}: {}.", refusal.text()).into());
        cx.notify();
    }

    /// Turning it on is confirmed too: then the way is known to work here.
    pub fn switch_confirming(&mut self, on: bool, cx: &mut Context<Self>) {
        let question = self
            .person
            .update(cx, |person, cx| person.ask(switching(on), cx));
        cx.spawn(async move |this, cx| {
            let answer = question.await;
            this.update(cx, |this, cx| match (answer, &mut this.store) {
                (Ok(()), Some(store)) => {
                    store.settings.confirm_person = on;
                    let saved = store.save_settings();
                    this.report(saved, cx);
                    this.person.update(cx, |person, _| person.forget());
                    this.agents
                        .update(cx, |agents, _| agents.require_person(on));
                    cx.notify();
                }
                // A second click: the first question is still on the screen.
                (Ok(()) | Err(Refusal::Busy), _) => {}
                (Err(refusal), _) => {
                    let what = match on {
                        true => t!("Подтверждение не включено"),
                        false => t!("Подтверждение осталось включённым"),
                    };
                    this.refused(what.into(), refusal, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Takes the mark "Боевой" off a host once the person is confirmed.
    pub fn unmark_confirmed(
        &mut self,
        host: Host,
        environment: Environment,
        cx: &mut Context<Self>,
    ) {
        let name = named(&host.name);
        let what = unmarking(&name);
        let question = self.person.update(cx, |person, cx| person.ask(&what, cx));
        cx.spawn(async move |this, cx| {
            let answer = question.await;
            this.update(cx, |this, cx| {
                let now = this
                    .store
                    .as_mut()
                    .and_then(|store| store.host_mut(&host.id));
                match (answer, now) {
                    (Ok(()), Some(now)) if same_host(&host, now) => {
                        now.set_environment(environment);
                        this.hosts_edited(cx);
                    }
                    (Ok(()), Some(_)) => {
                        let text = t!(
                            "Хост {name} остался боевым: он за это время изменился.",
                            name = name
                        );
                        this.problem = Some(text.into());
                        cx.notify();
                    }
                    (Ok(()), None) | (Err(Refusal::Busy), _) => {}
                    (Err(refusal), _) => {
                        this.refused(t!("Хост {name} остался боевым", name = name), refusal, cx)
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Starts, stops or restarts a container once the person is confirmed.
    /// The tab itself refuses when its connection changed meanwhile.
    pub fn docker_confirmed(
        &mut self,
        tab: &Entity<SessionTab>,
        request: DockerRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = tab.downgrade();
        let texts = (managing as Text, not_managed as Text);
        self.docker_guarded(tab, texts, window, cx, move |_, _, cx| {
            let _ = weak.update(cx, |tab, cx| tab.run_docker(request, cx));
        });
    }

    /// Lets into a container once the person is confirmed.
    pub fn entry_confirmed(
        &mut self,
        tab: &Entity<SessionTab>,
        entry: Entry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let same = tab.clone();
        let texts = (entering as Text, not_entered as Text);
        self.docker_guarded(tab, texts, window, cx, move |this, window, cx| {
            this.enter_container(&same, entry, window, cx)
        });
    }

    fn docker_guarded(
        &mut self,
        tab: &Entity<SessionTab>,
        (asked, refused): (Text, Text),
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let host = tab.read(cx).host.clone();
        let store = self.store.as_ref();
        let before = store.and_then(|store| store.host(&host.id)).cloned();
        let what = asked(&named(&host.name));
        let question = self
            .person
            .update(cx, |person, cx| person.ask_at_times(&what, cx));
        cx.spawn_in(window, async move |this, cx| {
            let answer = question.await;
            this.update_in(cx, |this, window, cx| {
                let failed = refused(&host.name);
                if let Err(refusal) = answer {
                    return this.refused(failed, refusal, cx);
                }
                let now = this.store.as_ref().and_then(|store| store.host(&host.id));
                let same = match (&before, now) {
                    (Some(before), Some(now)) => same_host(before, now),
                    // Deleted before the question already.
                    (None, None) => true,
                    _ => false,
                };
                if !same {
                    let why = t!("хост за это время изменился");
                    this.problem = Some(format!("{failed}: {why}.").into());
                    return cx.notify();
                }
                run(this, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Runs a snippet once the person is confirmed: these very words, in this
    /// very shell, or not at all.
    pub fn run_confirmed(
        &mut self,
        tab: &Entity<SessionTab>,
        host_id: &HostId,
        command: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.store.as_ref().and_then(|store| store.host(host_id)) else {
            return;
        };
        let (host, keys) = (host.clone(), run_bytes(command));
        let (shell, tab) = (tab.read(cx).shell_since(), tab.downgrade());
        let what = running(&named(&host.name));
        let question = self
            .person
            .update(cx, |person, cx| person.ask_at_times(&what, cx));
        cx.spawn_in(window, async move |this, cx| {
            let answer = question.await;
            this.update_in(cx, |this, window, cx| {
                let failed = t!("Сниппет не выполнен на «{}»", host.name);
                if let Err(refusal) = answer {
                    return this.refused(failed, refusal, cx);
                }
                let Some(tab) = this.terminal_of(Some(&tab), &host.id, t!("выполнен"), cx)
                else {
                    return;
                };
                let now = this.store.as_ref().and_then(|store| store.host(&host.id));
                let why = if !now.is_some_and(|now| same_host(&host, now)) {
                    t!("хост за это время изменился")
                } else if tab.read(cx).shell_since() != shell {
                    t!("терминал за это время переподключился")
                } else {
                    return tab.update(cx, |tab, cx| {
                        tab.show_file(false, window, cx);
                        tab.terminal
                            .update(cx, |terminal, cx| terminal.input(keys, cx));
                    });
                };
                this.problem = Some(format!("{failed}: {why}.").into());
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AgentAction, Allow, Arc, AtomicBool, AtomicU64, Duration, LAError,
        NSApplicationDidResignActiveNotification, NSError, NSNotificationCenter, NSString,
        NSWorkspace, NSWorkspaceWillSleepNotification, Refusal, SeqCst, Watch, agent_may, entering,
        managing, named, not_entered, not_managed, refusal, running, switching, unmarking,
    };

    #[test]
    fn only_a_yes_of_the_system_is_a_yes() {
        let error = |code: LAError| {
            // SAFETY: a domain and no further details.
            let error = unsafe {
                NSError::initWithDomain_code_userInfo(
                    objc2::AnyThread::alloc(),
                    &NSString::from_str("com.apple.LocalAuthentication"),
                    code.0,
                    None,
                )
            };
            refusal(Some(&error))
        };
        assert_eq!(error(LAError::UserCancel), Refusal::Cancelled);
        assert_eq!(error(LAError::AuthenticationFailed), Refusal::Failed);
        assert_eq!(error(LAError::PasscodeNotSet), Refusal::NoPassword);
        assert_eq!(error(LAError::SystemCancel), Refusal::Interrupted);
        assert_eq!(error(LAError::NotInteractive), Refusal::Unavailable);
        assert_eq!(error(LAError(7)), Refusal::Unavailable);
        assert_eq!(refusal(None), Refusal::Unavailable);
    }

    /// The centers used here do not leave this process.
    #[test]
    fn sleep_and_leaving_the_program_are_noticed() {
        let (asking, breaks) = <(Arc<AtomicBool>, Arc<AtomicU64>)>::default();
        let watch = Watch::new(&breaks, &asking);
        let system = NSWorkspace::sharedWorkspace().notificationCenter();
        let own = NSNotificationCenter::defaultCenter();
        // SAFETY: nobody else in this process listens to them.
        let post = |center: &NSNotificationCenter, name: &NSString| unsafe {
            center.postNotificationName_object(name, None);
        };
        // SAFETY: constants of AppKit.
        let (sleep, left) = unsafe {
            (
                NSWorkspaceWillSleepNotification,
                NSApplicationDidResignActiveNotification,
            )
        };
        post(&system, sleep);
        assert_eq!(breaks.load(SeqCst), 1);
        post(&own, left);
        assert_eq!(breaks.load(SeqCst), 2);
        // The question of the system takes the front itself.
        asking.store(true, SeqCst);
        post(&own, left);
        assert_eq!(breaks.load(SeqCst), 2);
        post(&system, sleep);
        assert_eq!(breaks.load(SeqCst), 3);
        drop(watch);
        post(&system, sleep);
        assert_eq!(breaks.load(SeqCst), 3);
    }

    /// macOS puts them after "Boxfish is trying to" and adds the full stop.
    #[test]
    fn the_english_questions_end_the_sentence_of_macos() {
        let _here = boxfish_lang::Here::new(boxfish_lang::Language::English);
        let host = named("db main");
        assert_eq!(
            agent_may(Allow::Once(AgentAction::RunCommand), &host),
            "let an agent run a command on the production server “db main”"
        );
        let mut all = vec![switching(true).into(), switching(false).into()];
        all.extend([unmarking(&host), running(&host), managing(&host)]);
        all.push(entering(&host));
        all.extend(
            [
                AgentAction::RunCommand,
                AgentAction::ListDir,
                AgentAction::ReadFile,
                AgentAction::WriteFile,
                AgentAction::ReadTerminal,
                AgentAction::ServerInfo,
                AgentAction::DockerList,
                AgentAction::DockerLogs,
                AgentAction::DockerStart,
                AgentAction::DockerStop,
                AgentAction::DockerRestart,
            ]
            .map(|action| agent_may(Allow::Once(action), &host)),
        );
        let hour = agent_may(Allow::ForTime(Duration::from_secs(60 * 60)), &host);
        assert_eq!(
            hour,
            "give an agent full access without questions to the production server “db main” for 1 hour"
        );
        all.push(hour);
        for what in all {
            assert!(what.starts_with(|c: char| c.is_ascii_lowercase()), "{what}");
            assert!(!what.ends_with('.'), "{what}");
            assert!(
                !what.contains(|c: char| c.is_alphabetic() && !c.is_ascii()),
                "{what}"
            );
        }
    }

    #[test]
    fn a_shell_in_a_container_has_words_of_its_own() {
        let texts = || {
            let host = named("db");
            [
                entering(&host),
                not_entered("db"),
                managing(&host),
                not_managed("db"),
            ]
        };
        assert_eq!(
            texts(),
            [
                "войти в контейнер на боевом сервере «db»",
                "Вход в контейнер не выполнен на «db»",
                "управлять контейнерами на боевом сервере «db»",
                "Команда Docker не выполнена на «db»",
            ]
        );
        let _here = boxfish_lang::Here::new(boxfish_lang::Language::English);
        assert_eq!(
            texts(),
            [
                "enter a container on the production server “db”",
                "The container was not entered on “db”",
                "manage containers on the production server “db”",
                "The Docker command did not run on “db”",
            ]
        );
    }

    #[test]
    fn the_name_of_a_host_stays_on_one_line() {
        assert_eq!(named("db\n main"), "«db main»");
        assert!(named(&"я".repeat(90)).chars().count() <= 42);
    }
}
