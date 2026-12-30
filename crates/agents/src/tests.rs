//! UI tests: the real screens in a headless window, agents that are real MCP
//! clients, and an SSH server inside the process. Nothing leaves 127.0.0.1.

#[path = "../../core/tests/common/mod.rs"]
mod common;
#[path = "../../telegram/src/tests/fake.rs"]
#[allow(dead_code)]
mod fake;
mod pass_tests;
mod unasked_tests;

use crate::{Agents, AgentsConfig, AgentsEvent, AgentsPage, GUARD, RequestCard, Waiting};
use boxfish_core::model::{AgentAccess, AuthMethod, Environment, Host};
use boxfish_core::secrets::{Secret, waits_text};
use boxfish_core::ssh::known_hosts;
use boxfish_mcp::{Broker, Clock, Endpoint, Limits, TerminalSnapshot};
use common::store::{FakeStore, Mood};
use common::{Interactive, ServerOptions, TestServer, USER, new_key};
use gpui_kit::{
    AppContext as _, Bounds, Context, Entity, InputEvent as _, IntoElement, MouseMoveEvent,
    ParentElement as _, Pixels, Point, Render, ScrollDelta, ScrollEvent, Styled as _,
    TestAppContext, VisualTestContext, Window, WindowHandle, base::Root, div, point, px, size,
    test::TestWindowExt as _,
};
use rmcp::ServiceExt as _;
use rmcp::model::{CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation};
use rmcp::service::{Peer, RoleClient, RunningService};
use russh::keys::{Algorithm, ssh_key::LineEnding};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering::SeqCst},
    time::Duration,
};
use tokio::task::JoinHandle;

const PASSWORD: &str = "correct horse";

struct Shell {
    page: Entity<AgentsPage>,
    card: Entity<RequestCard>,
}

impl Render for Shell {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .relative()
            .size_full()
            .flex()
            .child(self.page.clone())
            .child(self.card.clone())
    }
}

struct Reply {
    failed: bool,
    text: String,
}

impl Reply {
    fn json(&self) -> Value {
        assert!(!self.failed, "the call failed: {}", self.text);
        serde_json::from_str(&self.text).unwrap()
    }

    fn error(&self) -> &str {
        assert!(self.failed, "the call succeeded: {}", self.text);
        &self.text
    }
}

struct Agent {
    peer: Peer<RoleClient>,
    running: RunningService<RoleClient, ClientConfig>,
}

struct Stage {
    dir: tempfile::TempDir,
    server: TestServer,
    window: WindowHandle<Root>,
    agents: Entity<Agents>,
    broker: Broker,
    card: Entity<RequestCard>,
    page: Entity<AgentsPage>,
    runtime: tokio::runtime::Runtime,
    /// Times the window asked for attention.
    flashes: Rc<Cell<usize>>,
    opened: Rc<RefCell<Vec<String>>>,
}

#[derive(Default)]
struct Setup {
    /// The server takes the key that lies in the test's `ssh` folder.
    key: bool,
    /// The server's key is already in `known_hosts`.
    trusted: bool,
    interactive: Option<Interactive>,
    listen: bool,
    telegram: Option<boxfish_telegram::Config>,
    secrets: Option<std::sync::Arc<FakeStore>>,
    /// The window is high enough to have the whole page in it.
    tall: bool,
    /// What `cat /etc/os-release` prints on the server.
    os_release: Option<String>,
    clock: Clock,
}

fn ready() -> Setup {
    Setup {
        key: true,
        trusted: true,
        ..Setup::default()
    }
}

fn open(cx: &mut TestAppContext, setup: Setup) -> Stage {
    open_in(cx, setup, tempfile::tempdir().unwrap())
}

fn open_in(cx: &mut TestAppContext, setup: Setup, dir: tempfile::TempDir) -> Stage {
    cx.update(gpui_kit::init);
    // The window is woken by the threads of the broker and of the SSH core.
    cx.executor().allow_parking();
    let ssh_dir = dir.path().join("ssh");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&ssh_dir).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let mut options = ServerOptions::default();
    if setup.key {
        let key = new_key(Algorithm::Ed25519);
        let text = key.to_openssh(LineEnding::LF).unwrap();
        std::fs::write(ssh_dir.join("id_ed25519"), text.as_bytes()).unwrap();
        options.authorized = vec![key.public_key().clone()];
    }
    if let Some(interactive) = setup.interactive {
        options.interactive = interactive;
        options.methods = vec![russh::MethodKind::KeyboardInteractive];
    }
    if let Some(text) = setup.os_release {
        options.os_release = text;
    }
    let server = TestServer::start(options);
    let known = dir.path().join("known_hosts");
    if setup.trusted {
        let key = server.state.options.host_keys[0].public_key();
        known_hosts::learn(&known, "127.0.0.1", server.port, key).unwrap();
    }
    let config = AgentsConfig {
        listen: setup.listen.then(|| Endpoint::for_data_dir(&data).unwrap()),
        dir: Some(data),
        exe: r"C:\Apps\Boxfish\boxfish.exe".into(),
        known_hosts: Some(known),
        ssh_dir: Some(ssh_dir),
        use_agent: false,
        secrets: setup
            .secrets
            .map(|store| store as std::sync::Arc<dyn boxfish_core::secrets::Store>),
        limits: Limits::default(),
        clock: setup.clock,
        telegram: setup.telegram,
    };
    let flashes = Rc::new(Cell::new(0));
    let opened = Rc::new(RefCell::new(Vec::new()));
    let mut made = None;
    let window = cx.open_window(
        size(px(1180.), px(if setup.tall { 1600. } else { 740. })),
        |window, cx: &mut Context<Root>| {
            let agents = cx.new(|cx| Agents::new(config, Vec::new(), cx));
            let card = cx.new(|cx| {
                let mut card = RequestCard::new(agents.clone(), window, cx);
                let flashes = flashes.clone();
                card.on_attention(move |_, _| flashes.set(flashes.get() + 1));
                card
            });
            let page = cx.new(|cx| AgentsPage::new(agents.clone(), window, cx));
            let seen = opened.clone();
            cx.subscribe(&page, move |_, _, event: &AgentsEvent, _| {
                if let AgentsEvent::OpenHost(id) = event {
                    seen.borrow_mut().push(id.clone());
                }
            })
            .detach();
            let shell = cx.new(|_| Shell {
                page: page.clone(),
                card: card.clone(),
            });
            made = Some((agents, card, page));
            Root::new(shell, window, cx)
        },
    );
    let (agents, card, page) = made.unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let broker = agents.read_with(cx, |agents, _| agents.broker().clone());
    let stage = Stage {
        dir,
        server,
        window,
        broker,
        agents,
        card,
        page,
        runtime,
        flashes,
        opened,
    };
    stage.frame(cx);
    stage
}

impl Stage {
    fn in_window<R>(
        &self,
        cx: &mut TestAppContext,
        run: impl FnOnce(&mut Window, &mut gpui_kit::App) -> R,
    ) -> R {
        cx.update_window(self.window.into(), |_, window, cx| run(window, cx))
            .unwrap()
    }

    fn frame(&self, cx: &mut TestAppContext) {
        cx.run_until_parked();
        self.in_window(cx, |window, cx| window.render_frame(cx));
    }

    /// Lets the broker's threads and the window work until `done` holds.
    /// The test clock stands still, so the card's pause does not pass by itself.
    fn wait(
        &self,
        cx: &mut TestAppContext,
        what: &str,
        mut done: impl FnMut(&mut TestAppContext) -> bool,
    ) {
        for _ in 0..4000 {
            cx.run_until_parked();
            if done(cx) {
                self.frame(cx);
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("timed out waiting for {what}");
    }

    /// Lets the pause after a change of the card pass.
    fn arm(&self, cx: &mut TestAppContext) {
        cx.executor()
            .advance_clock(GUARD + Duration::from_millis(50));
        self.frame(cx);
    }

    fn host(&self, id: &str, name: &str, access: AgentAccess) -> Host {
        let mut host = Host::new(name, "127.0.0.1");
        host.id = id.into();
        host.port = self.server.port;
        host.user = USER.into();
        host.set_agent_access(access);
        host
    }

    fn set_hosts(&self, cx: &mut TestAppContext, hosts: Vec<Host>) {
        self.agents
            .update(cx, |agents, cx| agents.set_hosts(hosts, cx));
        self.frame(cx);
    }

    fn agent(&self, name: &str) -> Agent {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        self.broker.serve_stream(theirs);
        let config = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new(name, "1.0"),
        );
        let running = self
            .runtime
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(20), config.serve(ours)).await
            })
            .expect("the agent connects in time")
            .unwrap();
        Agent {
            peer: running.peer().clone(),
            running,
        }
    }

    fn start(&self, agent: &Agent, tool: &'static str, arguments: Value) -> JoinHandle<Reply> {
        let peer = agent.peer.clone();
        let Value::Object(arguments) = arguments else {
            panic!("arguments must be an object");
        };
        self.runtime.spawn(async move {
            let params = CallToolRequestParams::new(tool).with_arguments(arguments);
            let result = peer.call_tool(params).await.unwrap();
            let text = result
                .content
                .iter()
                .filter_map(|block| block.as_text())
                .map(|text| text.text.as_str())
                .collect::<String>();
            Reply {
                failed: result.is_error == Some(true),
                text,
            }
        })
    }

    fn reply(&self, cx: &mut TestAppContext, call: JoinHandle<Reply>) -> Reply {
        self.wait(cx, "the agent's reply", |_| call.is_finished());
        self.runtime.block_on(call).unwrap()
    }

    fn hang_up(&self, agent: Agent) {
        let _ = self.runtime.block_on(agent.running.cancel());
    }

    fn label(&self, cx: &mut TestAppContext, id: &'static str) -> Option<String> {
        self.in_window(cx, |window, cx| {
            window.render_frame(cx);
            let found = window.try_find(id)?;
            Some(found.label().unwrap_or_default().to_string())
        })
    }

    fn shows(&self, cx: &mut TestAppContext, id: &'static str) -> bool {
        self.label(cx, id).is_some()
    }

    fn click(&self, cx: &mut TestAppContext, id: &'static str) {
        self.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window.click(id, cx)
        });
        cx.run_until_parked();
    }

    fn waiting(&self, cx: &mut TestAppContext) -> usize {
        self.agents
            .read_with(cx, |agents, _| agents.waiting().len())
    }

    /// Waits until the card shows a request or a question and lets its pause pass.
    fn card_up(&self, cx: &mut TestAppContext, id: &'static str) {
        self.wait(cx, id, |cx| self.shows(cx, id));
        self.arm(cx);
    }

    fn journal(&self, cx: &mut TestAppContext, at: usize) -> String {
        let id: &'static str = Box::leak(format!("journal-{at}").into_boxed_str());
        self.label(cx, id).unwrap_or_default()
    }

    fn bounds(&self, cx: &mut TestAppContext, id: &'static str) -> Bounds<Pixels> {
        self.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window.find(id).bounds()
        })
    }
}

fn scrolled() -> Setup {
    Setup {
        tall: true,
        os_release: Some((1..=80).map(|at| format!("line {at}\n")).collect()),
        ..ready()
    }
}

impl Stage {
    /// Where the pointer is inside the box of a text that is at its top.
    fn over(&self, cx: &mut TestAppContext, id: &'static str) -> Point<Pixels> {
        self.bounds(cx, id).origin + point(px(20.), px(8.))
    }

    /// Turns the wheel there; a negative `by` goes down the text.
    fn wheel(&self, cx: &mut TestAppContext, at: Point<Pixels>, by: f32) {
        self.in_window(cx, |window, cx| {
            let moved = MouseMoveEvent {
                position: at,
                ..Default::default()
            };
            window.dispatch_event(moved.to_platform_input(), cx);
            window.render_frame(cx);
            let turned = ScrollEvent {
                position: at,
                delta: ScrollDelta::Pixels(point(px(0.), px(by))),
                ..Default::default()
            };
            window.dispatch_event(turned.to_platform_input(), cx);
            window.render_frame(cx);
        });
        self.frame(cx);
    }

    fn top(&self, cx: &mut TestAppContext, id: &'static str) -> Pixels {
        self.bounds(cx, id).origin.y
    }
}

/// Every box scrolls by itself: to the end of its text, moving no other.
#[track_caller]
fn scrolls_alone(
    stage: &Stage,
    cx: &mut TestAppContext,
    id: &'static str,
    height: f32,
    other: &'static str,
) {
    let (before, still) = (stage.bounds(cx, id), stage.top(cx, other));
    assert!(
        before.size.height > px(height),
        "{id} must be long: {before:?}"
    );
    let at = stage.over(cx, id);
    stage.wheel(cx, at, -100_000.);
    let after = stage.bounds(cx, id);
    let end = after.origin.y + after.size.height;
    assert!(
        end <= before.origin.y + px(height),
        "{id} stops short: {after:?}"
    );
    assert_eq!(stage.top(cx, other), still, "{other} moved with {id}");
    stage.wheel(cx, at, 100_000.);
    assert_eq!(stage.top(cx, id), before.origin.y);
}

#[gpui_kit::test]
fn a_long_reply_scrolls_to_its_end_and_a_new_line_starts_at_the_top(cx: &mut TestAppContext) {
    let stage = open(cx, scrolled());
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Allow)]);
    let agent = stage.agent("Claude Code");
    for reason in ["first", "second"] {
        let call = stage.start(
            &agent,
            "run_command",
            run("shop", "cat /etc/os-release", reason),
        );
        stage.reply(cx, call).json();
    }
    stage.wait(cx, "the journal", |cx| !stage.journal(cx, 1).is_empty());

    stage.click(cx, "journal-0");
    scrolls_alone(&stage, cx, "journal-reply", 340., "journal-command");

    // Redraws keep the place, also the one a new line brings.
    let at = stage.over(cx, "journal-reply");
    stage.wheel(cx, at, -200.);
    let place =
        |cx: &mut TestAppContext| stage.top(cx, "journal-reply") - stage.top(cx, "journal-command");
    let scrolled = place(cx);
    stage.frame(cx);
    let call = stage.start(&agent, "run_command", run("shop", "echo-both", "third"));
    stage.reply(cx, call).json();
    stage.wait(cx, "the third line", |cx| !stage.journal(cx, 2).is_empty());
    assert_eq!(place(cx), scrolled);

    // The line under it, opened, is not where the other one was left.
    stage.click(cx, "journal-2");
    let fresh = place(cx);
    assert_eq!(fresh, scrolled + px(200.));
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn the_two_boxes_of_a_write_scroll_apart_and_the_next_card_starts_at_the_top(
    cx: &mut TestAppContext,
) {
    let stage = open(cx, scrolled());
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Ask)]);
    let agent = stage.agent("Claude Code");
    let write = |name: &str| {
        json!({
            "host": "shop",
            "path": format!("/home/tester/{}{name}", "very-long-folder-name/".repeat(40)),
            "content": (1..=60).map(|at| format!("{name} {at}\n")).collect::<String>(),
            "reason": "test",
        })
    };
    let first = stage.start(&agent, "write_file", write("one"));
    stage.card_up(cx, "request-allow");
    let second = stage.start(&agent, "write_file", write("two"));
    stage.wait(cx, "the second request", |cx| stage.waiting(cx) == 2);

    scrolls_alone(&stage, cx, "request-content", 130., "request-subject");
    scrolls_alone(&stage, cx, "request-subject", 150., "request-content");

    let start = |cx: &mut TestAppContext| {
        stage.top(cx, "request-content") - stage.top(cx, "request-subject")
    };
    let fresh = start(cx);
    let at = stage.over(cx, "request-content");
    stage.wheel(cx, at, -200.);
    assert_eq!(start(cx), fresh - px(200.));
    stage.frame(cx);
    assert_eq!(start(cx), fresh - px(200.));

    stage.click(cx, "request-deny");
    stage.card_up(cx, "request-allow");
    assert_eq!(start(cx), fresh);
    stage.click(cx, "request-deny");
    stage.reply(cx, first).error();
    stage.reply(cx, second).error();
    stage.hang_up(agent);
}

fn run(host: &str, command: &str, reason: &str) -> Value {
    json!({"host": host, "command": command, "reason": reason})
}

#[gpui_kit::test]
fn a_request_shows_what_will_run_and_approval_runs_it(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Ask)]);
    assert!(!stage.shows(cx, "agent-card"));

    let agent = stage.agent("Claude Code");
    let call = stage.start(
        &agent,
        "run_command",
        run("shop", "echo-both", "Проверяю вывод"),
    );
    stage.wait(cx, "the card", |cx| stage.shows(cx, "request-allow"));

    assert_eq!(
        stage.label(cx, "card-title").as_deref(),
        Some("Агент просит выполнить команду")
    );
    assert_eq!(stage.label(cx, "card-host").as_deref(), Some("на Магазин"));
    assert_eq!(
        stage.label(cx, "request-subject").as_deref(),
        Some("echo-both")
    );
    assert_eq!(
        stage.label(cx, "request-reason").as_deref(),
        Some("Агент объясняет: Проверяю вывод")
    );
    assert_eq!(
        stage.label(cx, "card-agent").as_deref(),
        Some("Называет себя: Claude Code 1.0")
    );
    assert!(!stage.shows(cx, "card-counter"));
    assert!(!stage.shows(cx, "card-production"));
    assert!(!stage.shows(cx, "request-warning"));
    assert!(stage.shows(cx, "request-always"));

    // The card appeared a moment ago: a click that was on its way to
    // something else does not answer it.
    assert!(!stage.card.read_with(cx, |card, _| card.is_armed()));
    stage.click(cx, "request-allow");
    assert_eq!(stage.waiting(cx), 1);

    stage.arm(cx);
    // The card has no focus: keys do not press its buttons.
    stage.in_window(cx, |window, cx| {
        window.press("enter", cx);
        window.press("space", cx);
        window.press("escape", cx);
    });
    cx.run_until_parked();
    assert_eq!(stage.waiting(cx), 1);
    assert!(!call.is_finished());

    stage.click(cx, "request-allow");
    assert_eq!(stage.waiting(cx), 0);
    let reply = stage.reply(cx, call).json();
    assert_eq!(reply["untrusted"]["stdout"], "out");
    assert_eq!(reply["exit_code"], 3);
    assert!(!stage.shows(cx, "agent-card"));

    stage.wait(cx, "the journal", |cx| !stage.journal(cx, 0).is_empty());
    assert_eq!(
        stage.journal(cx, 0),
        "Магазин | Команда | echo-both | Разрешено тобой"
    );
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn a_journal_line_opens_the_whole_command_and_its_output(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Allow)]);
    let agent = stage.agent("Claude Code");
    let call = stage.start(
        &agent,
        "run_command",
        run("shop", "echo-both", "Проверяю вывод"),
    );
    stage.reply(cx, call).json();
    stage.wait(cx, "the journal", |cx| !stage.journal(cx, 0).is_empty());
    assert!(!stage.shows(cx, "journal-command"));

    stage.click(cx, "journal-0");
    assert_eq!(
        stage.label(cx, "journal-command").as_deref(),
        Some("echo-both")
    );
    assert_eq!(
        stage.label(cx, "journal-reason").as_deref(),
        Some("Агент объяснил: Проверяю вывод")
    );
    assert_eq!(stage.label(cx, "journal-reply").as_deref(), Some("out"));
    assert_eq!(stage.label(cx, "journal-reply-2").as_deref(), Some("err"));
    stage.click(cx, "journal-reply-copy");
    let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some("out"));

    // A new line on top does not close or move the open one.
    let call = stage.start(&agent, "run_command", run("shop", "echo-both", "ещё раз"));
    stage.reply(cx, call).json();
    stage.wait(cx, "the second line", |cx| !stage.journal(cx, 1).is_empty());
    assert_eq!(
        stage.label(cx, "journal-reason").as_deref(),
        Some("Агент объяснил: Проверяю вывод")
    );
    stage.click(cx, "journal-1");
    assert!(!stage.shows(cx, "journal-command"));
    stage.hang_up(agent);

    // After a restart the output is read back from the encrypted file.
    let dir = stage.dir;
    let stage = open_in(cx, ready(), dir);
    stage.click(cx, "journal-0");
    assert_eq!(
        stage.label(cx, "journal-command").as_deref(),
        Some("echo-both")
    );
    if boxfish_mcp::REPLIES_SAVED {
        stage.wait(cx, "the saved output", |cx| {
            stage.shows(cx, "journal-reply")
        });
        assert_eq!(stage.label(cx, "journal-reply").as_deref(), Some("out"));
    }

    // «Очистить» asks first, then removes everything.
    stage.click(cx, "journal-clear");
    assert!(stage.shows(cx, "journal-0"));
    stage.click(cx, "ok");
    stage.wait(cx, "an empty journal", |cx| {
        stage.shows(cx, "agents-no-journal")
    });
    let replies = stage.dir.path().join("data").join("agent-replies");
    let left = std::fs::read_dir(replies).map_or(0, |files| files.count());
    assert_eq!(left, 0);
}

/// `count` saved lines, the newest `step` ago and each older by as much.
fn saved_journal(count: u64, step: Duration) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let lines: String = (1..=count)
        .rev()
        .map(|at| {
            let entry = json!({
                "time_ms": (now - step * at as u32).as_millis() as u64,
                "agent": "Claude Code", "agent_id": 1, "host_id": "shop",
                "host": if at % 2 == 0 { "Касса" } else { "Магазин" },
                "action": "run_command", "subject": format!("echo {at}"),
                "outcome": "done", "detail": "без вопроса",
            });
            format!("{entry}\n")
        })
        .collect();
    std::fs::write(data.join("agent-journal.jsonl"), lines).unwrap();
    dir
}

fn type_into(stage: &Stage, cx: &mut TestAppContext, id: &'static str, text: &str) {
    stage.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
        window.press("secondary-a", cx);
        window.press("backspace", cx);
        window.input(text, cx);
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn the_journal_is_searched_by_words_also_in_the_output(cx: &mut TestAppContext) {
    let dir = saved_journal(5, Duration::from_secs(60));
    let stage = open_in(cx, ready(), dir);
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Allow)]);
    let agent = stage.agent("Codex");
    let call = stage.start(
        &agent,
        "run_command",
        run("shop", "cat /etc/os-release", "Узнаю систему"),
    );
    stage.reply(cx, call).json();
    stage.wait(cx, "the new line", |cx| {
        stage.journal(cx, 0).contains("os-release")
    });
    assert!(!stage.shows(cx, "journal-found"));

    type_into(&stage, cx, "journal-search", "КАССА echo");
    assert_eq!(
        stage.label(cx, "journal-found").as_deref(),
        Some("Найдено: 2 из 6")
    );
    assert!(stage.journal(cx, 0).contains("echo 2"));
    assert!(stage.journal(cx, 1).contains("echo 4"));
    assert!(stage.journal(cx, 2).is_empty());

    // Only in what the server answered.
    type_into(&stage, cx, "journal-search", "ubuntu");
    assert!(stage.journal(cx, 0).contains("os-release"));
    assert!(stage.journal(cx, 1).is_empty());

    type_into(&stage, cx, "journal-search", "нет такого");
    assert_eq!(
        stage.label(cx, "journal-found").as_deref(),
        Some("Найдено: 0 из 6")
    );
    type_into(&stage, cx, "journal-search", "");
    assert!(!stage.shows(cx, "journal-found"));
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn the_journal_is_filtered_by_time(cx: &mut TestAppContext) {
    // 25 minutes, 50 minutes, 75 minutes ago and so on.
    let dir = saved_journal(4, Duration::from_secs(25 * 60));
    let stage = open_in(cx, ready(), dir);
    let period = |cx: &mut TestAppContext, at: usize| {
        stage.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window.within("journal-period").click(at, cx);
        });
        cx.run_until_parked();
    };
    let found = |cx: &mut TestAppContext| stage.label(cx, "journal-found");
    period(cx, 1);
    assert_eq!(found(cx).as_deref(), Some("Найдено: 2 из 4"));
    period(cx, 3);
    assert_eq!(found(cx), None);

    period(cx, 4);
    assert_eq!(found(cx), None);
    let ago = |minutes: i64| {
        let at = jiff::ZonedDateTime::now() - jiff::SignedDuration::from_mins(minutes);
        at.strftime("%d.%m.%Y %H:%M").to_string()
    };
    type_into(&stage, cx, "journal-from", &ago(80));
    assert_eq!(found(cx).as_deref(), Some("Найдено: 3 из 4"));
    type_into(&stage, cx, "journal-to", &ago(40));
    assert_eq!(found(cx).as_deref(), Some("Найдено: 2 из 4"));
    assert!(stage.journal(cx, 0).contains("echo 2"));

    // What cannot be read is said and does not hide lines.
    assert!(!stage.shows(cx, "journal-wrong"));
    type_into(&stage, cx, "journal-to", "вчера");
    assert!(stage.shows(cx, "journal-wrong"));
    assert_eq!(found(cx).as_deref(), Some("Найдено: 3 из 4"));
    period(cx, 0);
    assert_eq!(found(cx), None);
}

#[gpui_kit::test]
fn the_journal_is_filtered_by_host(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let line = |ms: u64, id: &str, host: &str, subject: &str| {
        json!({"time_ms": ms, "agent": "Codex", "agent_id": 1, "host_id": id, "host": host,
               "action": "run_command", "subject": subject, "outcome": "done"})
        .to_string()
            + "\n"
    };
    // The shop was renamed: both its lines belong to one host.
    let lines = line(1, "shop", "Лавка", "one")
        + &line(2, "till", "Касса", "two")
        + &line(3, "shop", "Магазин", "three");
    std::fs::write(data.join("agent-journal.jsonl"), lines).unwrap();
    let stage = open_in(cx, ready(), dir);
    let pick = |cx: &mut TestAppContext, id: Option<&str>| {
        stage
            .page
            .update(cx, |page, cx| page.pick_host(id.map(Into::into), cx));
        stage.label(cx, "journal-host").unwrap()
    };
    assert_eq!(
        stage.label(cx, "journal-host").as_deref(),
        Some("Все хосты")
    );
    assert_eq!(pick(cx, Some("shop")), "Магазин");
    assert_eq!(
        stage.label(cx, "journal-found").as_deref(),
        Some("Найдено: 2 из 3")
    );
    assert!(stage.journal(cx, 0).contains("three"));
    assert!(stage.journal(cx, 1).contains("one"));
    // Together with the words.
    type_into(&stage, cx, "journal-search", "two");
    assert!(stage.journal(cx, 0).is_empty());
    assert_eq!(pick(cx, Some("till")), "Касса");
    assert!(stage.journal(cx, 0).contains("two"));
    assert_eq!(pick(cx, None), "Все хосты");

    // A line from before outputs were saved says so.
    stage.click(cx, "journal-0");
    assert!(stage.shows(cx, "journal-no-record"));
}

#[gpui_kit::test]
fn a_long_journal_is_shown_in_parts_and_searched_whole(cx: &mut TestAppContext) {
    let dir = saved_journal(1500, Duration::from_secs(1));
    let stage = open_in(cx, ready(), dir);
    assert!(stage.journal(cx, 99).contains("echo 100"));
    assert!(stage.journal(cx, 100).is_empty());
    assert!(stage.shows(cx, "journal-more"));
    type_into(&stage, cx, "journal-search", "1499");
    assert!(stage.journal(cx, 0).contains("echo 1499"));
    assert!(!stage.shows(cx, "journal-more"));
}

#[gpui_kit::test]
fn a_denied_request_does_not_run(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Ask)]);
    let agent = stage.agent("Codex");
    let call = stage.start(&agent, "run_command", run("shop", "echo-both", ""));
    stage.card_up(cx, "request-deny");
    assert_eq!(
        stage.label(cx, "request-reason").as_deref(),
        Some("Агент не объяснил, зачем это нужно.")
    );
    stage.click(cx, "request-deny");
    let reply = stage.reply(cx, call);
    assert!(reply.error().contains("denied"), "{}", reply.text);
    assert!(!stage.shows(cx, "agent-card"));
    assert_eq!(
        stage
            .server
            .state
            .accepted
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    stage.wait(cx, "the journal", |cx| !stage.journal(cx, 0).is_empty());
    assert_eq!(
        stage.journal(cx, 0),
        "Магазин | Команда | echo-both | Отклонено тобой"
    );
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn always_allow_makes_a_rule_that_can_be_revoked(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Ask)]);
    assert!(stage.shows(cx, "agents-no-rules"));
    let agent = stage.agent("Claude Code");

    let call = stage.start(&agent, "run_command", run("shop", "echo-both", "раз"));
    stage.card_up(cx, "request-always");
    stage.click(cx, "request-always");
    assert_eq!(stage.reply(cx, call).json()["exit_code"], 3);

    let rule = stage
        .agents
        .read_with(cx, |agents, _| agents.rules()[0].clone());
    let row: &'static str = Box::leak(format!("rule-{}", rule.id).into_boxed_str());
    let revoke: &'static str = Box::leak(format!("rule-revoke-{}", rule.id).into_boxed_str());
    assert_eq!(stage.label(cx, row).as_deref(), Some("Магазин: echo-both"));
    assert!(!stage.shows(cx, "agents-no-rules"));

    // The same command again: no question.
    let call = stage.start(&agent, "run_command", run("shop", "echo-both", "два"));
    assert_eq!(stage.reply(cx, call).json()["exit_code"], 3);
    assert_eq!(stage.waiting(cx), 0);
    stage.wait(cx, "the journal", |cx| {
        stage.journal(cx, 0).ends_with("Без вопроса")
    });

    // Another command is not covered by the rule.
    let other = stage.start(&agent, "run_command", run("shop", "echo-both --all", "три"));
    stage.card_up(cx, "request-deny");
    stage.click(cx, "request-deny");
    stage.reply(cx, other).error();

    stage.click(cx, revoke);
    stage.frame(cx);
    assert!(stage.shows(cx, "agents-no-rules"));
    let call = stage.start(&agent, "run_command", run("shop", "echo-both", "четыре"));
    stage.card_up(cx, "request-deny");
    stage.click(cx, "request-deny");
    stage.reply(cx, call).error();
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn production_and_writing_have_no_always_button(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    let mut live = stage.host("live", "Касса", AgentAccess::Allow);
    live.environment = Environment::Production;
    stage.set_hosts(
        cx,
        vec![live, stage.host("shop", "Магазин", AgentAccess::Ask)],
    );
    let agent = stage.agent("Claude Code");

    // "Сразу" does not exist on a production host: it still asks.
    let call = stage.start(&agent, "run_command", run("live", "echo-both", "боевой"));
    stage.card_up(cx, "request-allow");
    assert_eq!(
        stage.label(cx, "card-production").as_deref(),
        Some("боевой сервер")
    );
    assert!(!stage.shows(cx, "request-always"));
    stage.click(cx, "request-allow");
    assert_eq!(stage.reply(cx, call).json()["exit_code"], 3);

    let call = stage.start(
        &agent,
        "write_file",
        json!({"host": "shop", "path": "/home/tester/note.txt", "content": "первая\nвторая\u{200b}\n",
               "reason": "Сохраняю заметку"}),
    );
    stage.card_up(cx, "request-allow");
    assert_eq!(
        stage.label(cx, "card-title").as_deref(),
        Some("Агент просит записать файл")
    );
    assert_eq!(
        stage.label(cx, "request-subject").as_deref(),
        Some("/home/tester/note.txt")
    );
    // The person sees what will be written, with the invisible character named.
    assert_eq!(
        stage.label(cx, "request-content").as_deref(),
        Some("первая\nвторая⟦ZWSP⟧\n")
    );
    assert!(stage.shows(cx, "request-content-warning"));
    assert!(!stage.shows(cx, "request-always"));
    assert!(!stage.shows(cx, "card-production"));
    stage.click(cx, "request-allow");
    stage.reply(cx, call).json();
    let written = {
        let fs = stage.server.state.fs.lock().unwrap();
        fs.file("/home/tester/note.txt").map(<[u8]>::to_vec)
    };
    assert_eq!(
        written.as_deref(),
        Some("первая\nвторая\u{200b}\n".as_bytes())
    );
    assert!(
        stage
            .agents
            .read_with(cx, |agents, _| agents.rules().is_empty())
    );
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn hidden_characters_are_named_and_warned_about(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Ask)]);
    let agent = stage.agent("Claude\u{202e}Code");
    let call = stage.start(
        &agent,
        "run_command",
        run("shop", "ls\u{202e} /tmp\nrm -rf /", "просто\u{200b}смотрю"),
    );
    stage.card_up(cx, "request-deny");
    assert_eq!(
        stage.label(cx, "request-subject").as_deref(),
        Some("ls⟦RLO⟧ /tmp⟦LF⟧\nrm -rf /")
    );
    assert!(stage.shows(cx, "request-warning"));
    assert_eq!(
        stage.label(cx, "request-reason").as_deref(),
        Some("Агент объясняет: просто⟦ZWSP⟧смотрю")
    );
    assert_eq!(
        stage.label(cx, "card-agent").as_deref(),
        Some("Называет себя: Claude⟦RLO⟧Code 1.0")
    );
    stage.click(cx, "request-deny");
    stage.reply(cx, call).error();
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn a_new_request_waits_in_the_queue_and_never_lands_under_the_cursor(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Ask)]);
    let agent = stage.agent("Claude Code");
    let first = stage.start(&agent, "run_command", run("shop", "echo-both", "первый"));
    stage.card_up(cx, "request-allow");
    let allow = stage.bounds(cx, "request-allow");

    let second = stage.start(&agent, "run_command", run("shop", "big 10", "второй"));
    stage.wait(cx, "the second request", |cx| stage.waiting(cx) == 2);
    // The first one stays under the buttons, and they are still live.
    assert_eq!(
        stage.label(cx, "request-subject").as_deref(),
        Some("echo-both")
    );
    assert_eq!(stage.label(cx, "card-counter").as_deref(), Some("1 из 2"));
    assert!(stage.card.read_with(cx, |card, _| card.is_armed()));
    assert_eq!(stage.bounds(cx, "request-allow"), allow);

    stage.click(cx, "request-allow");
    assert_eq!(stage.reply(cx, first).json()["exit_code"], 3);
    stage.frame(cx);
    // Now the second one is shown: a double click must not approve it too.
    assert_eq!(
        stage.label(cx, "request-subject").as_deref(),
        Some("big 10")
    );
    assert!(!stage.shows(cx, "card-counter"));
    assert!(!stage.card.read_with(cx, |card, _| card.is_armed()));
    stage.click(cx, "request-allow");
    stage.click(cx, "request-deny");
    assert_eq!(stage.waiting(cx), 1);
    assert!(!second.is_finished());

    stage.arm(cx);
    stage.click(cx, "request-deny");
    stage.reply(cx, second).error();
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn stop_all_cuts_agents_off_until_resumed(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Allow)]);
    let agent = stage.agent("Claude Code");
    assert!(stage.shows(cx, "agents-stop"));
    assert!(!stage.shows(cx, "agents-stopped"));

    let running = stage.start(&agent, "run_command", run("shop", "sleep", "долго"));
    stage.wait(cx, "the command to start", |_| {
        stage
            .server
            .state
            .accepted
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
    });
    std::thread::sleep(Duration::from_millis(300));
    stage.click(cx, "agents-stop");
    let reply = stage.reply(cx, running);
    assert!(reply.error().contains("stopped"), "{}", reply.text);
    assert!(stage.shows(cx, "agents-stopped"));
    assert!(stage.shows(cx, "agents-resume"));
    assert!(!stage.shows(cx, "agents-stop"));

    let refused = stage.start(&agent, "run_command", run("shop", "echo-both", ""));
    stage.reply(cx, refused).error();

    stage.click(cx, "agents-resume");
    stage.frame(cx);
    assert!(!stage.shows(cx, "agents-stopped"));
    let call = stage.start(&agent, "run_command", run("shop", "echo-both", ""));
    assert_eq!(stage.reply(cx, call).json()["exit_code"], 3);
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn a_new_server_key_and_a_password_are_asked_from_the_person(cx: &mut TestAppContext) {
    // No key file and nothing in known_hosts: Boxfish has to ask twice.
    let stage = open(cx, Setup::default());
    let mut host = stage.host("shop", "Магазин", AgentAccess::Allow);
    host.auth = AuthMethod::Password;
    stage.set_hosts(cx, vec![host]);
    let agent = stage.agent("Claude Code");
    let call = stage.start(&agent, "run_command", run("shop", "echo-both", ""));

    stage.card_up(cx, "question-fingerprint");
    assert_eq!(
        stage.label(cx, "card-title").as_deref(),
        Some("Новый сервер")
    );
    assert_eq!(
        stage.label(cx, "card-host").as_deref(),
        Some("Агент подключается к Магазин")
    );
    let print = stage.label(cx, "question-fingerprint").unwrap();
    assert!(print.starts_with("ssh-ed25519 SHA256:"), "{print}");
    let known = stage.dir.path().join("known_hosts");
    assert!(!known.exists());
    stage.click(cx, "question-ok");

    stage.card_up(cx, "question-secret");
    assert_eq!(
        stage.label(cx, "card-title").as_deref(),
        Some("Нужен пароль")
    );
    assert!(known.exists());
    assert!(!stage.shows(cx, "question-wrong"));
    stage.in_window(cx, |window, cx| {
        window.click("question-secret", cx);
        window.input("not it", cx);
        window.press("enter", cx);
    });
    cx.run_until_parked();

    stage.wait(cx, "the second try", |cx| stage.shows(cx, "question-wrong"));
    stage.arm(cx);
    stage.in_window(cx, |window, cx| {
        window.click("question-secret", cx);
        window.input(PASSWORD, cx);
    });
    stage.click(cx, "question-ok");
    let reply = stage.reply(cx, call);
    assert_eq!(reply.json()["exit_code"], 3);
    // Neither the answer nor the question reached the agent.
    assert!(!reply.text.contains(PASSWORD));
    assert!(!stage.shows(cx, "agent-card"));
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn refusing_a_server_key_fails_the_call_and_trusts_nothing(cx: &mut TestAppContext) {
    let stage = open(
        cx,
        Setup {
            key: true,
            ..Setup::default()
        },
    );
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Allow)]);
    let agent = stage.agent("Claude Code");
    let call = stage.start(&agent, "run_command", run("shop", "echo-both", ""));
    stage.card_up(cx, "question-fingerprint");
    stage.click(cx, "question-cancel");
    stage.reply(cx, call).error();
    assert!(!stage.dir.path().join("known_hosts").exists());
    assert!(!stage.shows(cx, "agent-card"));
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn a_code_from_the_server_is_typed_by_the_person(cx: &mut TestAppContext) {
    let stage = open(
        cx,
        Setup {
            trusted: true,
            interactive: Some(Interactive::PasswordThenCode),
            ..Setup::default()
        },
    );
    let mut host = stage.host("shop", "Магазин", AgentAccess::Allow);
    host.auth = AuthMethod::Password;
    stage.set_hosts(cx, vec![host]);
    let agent = stage.agent("Claude Code");
    let call = stage.start(&agent, "run_command", run("shop", "echo-both", ""));

    // Each round of the server's questions is a card of its own.
    for answer in [PASSWORD, common::CODE] {
        stage.wait(cx, "a question", |cx| {
            stage.shows(cx, "question-secret") || stage.shows(cx, "question-answer-0")
        });
        stage.arm(cx);
        let field = match stage.shows(cx, "question-secret") {
            true => "question-secret",
            false => "question-answer-0",
        };
        stage.in_window(cx, |window, cx| {
            window.click(field, cx);
            window.input(answer, cx);
        });
        stage.click(cx, "question-ok");
        stage.wait(cx, "the answer to be taken", |cx| {
            call.is_finished() || !stage.card.read_with(cx, |card, _| card.is_armed())
        });
    }
    let reply = stage.reply(cx, call);
    assert_eq!(reply.json()["exit_code"], 3);
    assert!(!reply.text.contains(common::CODE));
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn the_terminal_of_an_open_tab_is_read_only_for_its_own_server(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    let host = stage.host("shop", "Магазин", AgentAccess::Allow);
    let target = host.target();
    stage.set_hosts(
        cx,
        vec![host, stage.host("idle", "Склад", AgentAccess::Allow)],
    );
    let screens = Rc::new(RefCell::new(target.clone()));
    let source = screens.clone();
    stage.agents.update(cx, |agents, _| {
        agents.set_screen(move |host_id, _| {
            (host_id == "shop").then(|| TerminalSnapshot {
                target: source.borrow().clone(),
                text: "tester@shop:~$ uptime\n up 3 days\n".into(),
            })
        })
    });
    let agent = stage.agent("Claude Code");

    let call = stage.start(
        &agent,
        "read_terminal",
        json!({"host": "shop", "reason": ""}),
    );
    let reply = stage.reply(cx, call).json();
    assert_eq!(
        reply["untrusted"]["text"],
        "tester@shop:~$ uptime\n up 3 days\n"
    );

    // No tab is open for this host.
    let call = stage.start(
        &agent,
        "read_terminal",
        json!({"host": "idle", "reason": ""}),
    );
    stage.reply(cx, call).error();

    // The tab is still connected to the server the host pointed at before.
    *screens.borrow_mut() = "tester@198.51.100.7".into();
    let call = stage.start(
        &agent,
        "read_terminal",
        json!({"host": "shop", "reason": ""}),
    );
    let reply = stage.reply(cx, call);
    assert!(!reply.error().contains("uptime"), "{}", reply.text);
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn the_page_lists_agents_and_only_the_hosts_they_may_see(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    assert!(stage.shows(cx, "agents-nobody"));
    assert_eq!(
        stage.label(cx, "agents-no-hosts").as_deref(),
        Some("Ни одного. Доступ включается в настройках хоста.")
    );
    assert!(stage.shows(cx, "agents-no-journal"));

    let mut live = stage.host("live", "Касса", AgentAccess::Allow);
    live.environment = Environment::Production;
    stage.set_hosts(
        cx,
        vec![
            stage.host("shop", "Магазин", AgentAccess::Ask),
            stage.host("lab", "Стенд", AgentAccess::Allow),
            stage.host("home", "Домашний", AgentAccess::None),
            live,
        ],
    );
    assert!(!stage.shows(cx, "agents-no-hosts"));
    assert_eq!(
        stage.label(cx, "agent-host-shop").as_deref(),
        Some("Магазин: спрашивает")
    );
    assert_eq!(
        stage.label(cx, "agent-host-lab").as_deref(),
        Some("Стенд: сразу")
    );
    // Production never runs without a question, whatever is saved.
    assert_eq!(
        stage.label(cx, "agent-host-live").as_deref(),
        Some("Касса: спрашивает")
    );
    assert!(!stage.shows(cx, "agent-host-home"));
    stage.click(cx, "agent-host-lab");
    assert_eq!(*stage.opened.borrow(), vec!["lab".to_string()]);

    let agent = stage.agent("Claude Code");
    stage.wait(cx, "the agent's chip", |cx| stage.shows(cx, "agent-on-0"));
    assert_eq!(
        stage.label(cx, "agent-on-0").as_deref(),
        Some("Claude Code: работает")
    );
    assert!(!stage.shows(cx, "agents-nobody"));

    let call = stage.start(&agent, "list_hosts", json!({}));
    let listed = stage.reply(cx, call).text;
    assert!(listed.contains("Магазин") && listed.contains("Стенд") && listed.contains("Касса"));
    assert!(!listed.contains("Домашний"), "{listed}");

    stage.hang_up(agent);
    stage.wait(cx, "the agent to leave", |cx| {
        stage.shows(cx, "agent-off-0")
    });
    assert!(!stage.shows(cx, "agent-on-0"));
    let left = stage.label(cx, "agent-off-0").unwrap();
    assert!(left.starts_with("Claude Code: был в "), "{left}");
}

#[gpui_kit::test]
fn hiding_a_host_takes_its_request_and_its_rules_away(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Ask)]);
    let agent = stage.agent("Claude Code");
    let call = stage.start(&agent, "run_command", run("shop", "echo-both", ""));
    stage.card_up(cx, "request-always");
    stage.click(cx, "request-always");
    stage.reply(cx, call).json();
    assert_eq!(
        stage.agents.read_with(cx, |agents, _| agents.rules().len()),
        1
    );

    let waiting = stage.start(&agent, "run_command", run("shop", "big 10", ""));
    stage.card_up(cx, "request-allow");
    // The person switches agents off for the host while a request waits.
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::None)]);
    assert!(
        stage
            .agents
            .read_with(cx, |agents, _| agents.rules().is_empty())
    );
    assert!(stage.shows(cx, "agents-no-rules"));
    if stage.shows(cx, "request-allow") {
        stage.click(cx, "request-allow");
    }
    stage.reply(cx, waiting).error();
    stage.wait(cx, "the card to go", |cx| !stage.shows(cx, "agent-card"));
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn the_connect_dialog_gives_the_line_for_each_agent(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    stage.click(cx, "agents-connect");
    stage.frame(cx);
    let claude = r#"claude mcp add --scope user boxfish -- "C:\Apps\Boxfish\boxfish.exe" mcp"#;
    assert_eq!(stage.label(cx, "connect-line").as_deref(), Some(claude));
    assert_eq!(stage.label(cx, "connect-copied").as_deref(), Some(""));

    stage.click(cx, "connect-copy");
    stage.frame(cx);
    assert_eq!(
        stage.label(cx, "connect-copied").as_deref(),
        Some("Скопировано")
    );
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some(claude));

    stage.in_window(cx, |window, cx| {
        window.within("connect-kind").click(1usize, cx)
    });
    stage.frame(cx);
    assert_eq!(
        stage.label(cx, "connect-line").as_deref(),
        Some(r#"codex mcp add boxfish -- "C:\Apps\Boxfish\boxfish.exe" mcp"#)
    );
    assert_eq!(stage.label(cx, "connect-copied").as_deref(), Some(""));

    stage.in_window(cx, |window, cx| {
        window.within("connect-kind").click(2usize, cx)
    });
    stage.frame(cx);
    let json: Value = serde_json::from_str(&stage.label(cx, "connect-line").unwrap()).unwrap();
    assert_eq!(
        json["mcpServers"]["boxfish"]["command"],
        r"C:\Apps\Boxfish\boxfish.exe"
    );
    assert_eq!(json["mcpServers"]["boxfish"]["args"], json!(["mcp"]));

    stage.click(cx, "connect-close");
    stage.frame(cx);
    assert!(!stage.shows(cx, "connect-line"));
}

#[gpui_kit::test]
fn an_inactive_window_asks_for_attention_without_saying_what(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Ask)]);
    let agent = stage.agent("Claude Code");

    // The person is looking at the window: nothing blinks.
    stage.in_window(cx, |window, _| window.activate_window());
    cx.run_until_parked();
    assert!(stage.in_window(cx, |window, _| window.is_window_active()));
    let call = stage.start(&agent, "run_command", run("shop", "echo-both", ""));
    stage.card_up(cx, "request-deny");
    assert_eq!(stage.flashes.get(), 0);
    stage.click(cx, "request-deny");
    stage.reply(cx, call).error();

    VisualTestContext::from_window(stage.window.into(), cx).deactivate_window();
    let call = stage.start(&agent, "run_command", run("shop", "echo-both", ""));
    stage.card_up(cx, "request-deny");
    // The hook has no access to the request at all.
    assert_eq!(stage.flashes.get(), 1);
    stage.click(cx, "request-deny");
    stage.reply(cx, call).error();
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn an_inactive_window_tells_through_the_system_that_an_agent_waits(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    cx.update(|cx| cx.set_app_identity("Boxfish.Test", "Boxfish"));
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Ask)]);
    let agent = stage.agent("Claude Code");
    let ask = |cx: &mut TestAppContext, command: &str| {
        let before = stage.waiting(cx);
        let call = stage.start(&agent, "run_command", run("shop", command, "причина"));
        stage.wait(cx, "the request", |cx| stage.waiting(cx) > before);
        call
    };
    let activate = |cx: &mut TestAppContext| {
        stage.in_window(cx, |window, _| window.activate_window());
        cx.run_until_parked();
    };
    let deactivate = |cx: &mut TestAppContext| {
        VisualTestContext::from_window(stage.window.into(), cx).deactivate_window();
        cx.run_until_parked();
    };

    // The person is looking at the window.
    activate(cx);
    let first = ask(cx, "echo secret-one");
    assert!(cx.shown_system_notifications().is_empty());

    deactivate(cx);
    let second = ask(cx, "echo secret-two");
    let out = cx.delivered_system_notifications();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].title, "Агент просит выполнить команду");
    assert_eq!(out[0].body, "Магазин. Всего ждут ответа: 2.");
    // Neither the command nor the agent's words leave the window.
    let text = format!("{out:?}");
    assert!(!text.contains("secret") && !text.contains("причина"));

    // A click brings the window up, and the notification is gone.
    cx.simulate_system_notification_response(gpui_kit::SystemNotificationResponse {
        tag: out[0].tag.clone(),
        action_id: None,
    });
    cx.run_until_parked();
    assert!(stage.in_window(cx, |window, _| window.is_window_active()));
    assert!(cx.delivered_system_notifications().is_empty());

    // Nothing is left to answer: the notification goes too.
    deactivate(cx);
    let third = ask(cx, "echo three");
    assert_eq!(cx.delivered_system_notifications().len(), 1);
    stage.broker.stop_all();
    stage.wait(cx, "no requests", |cx| stage.waiting(cx) == 0);
    assert!(cx.delivered_system_notifications().is_empty());
    stage.broker.resume();
    for call in [first, second, third] {
        stage.reply(cx, call).error();
    }

    // Switched off.
    stage.card.update(cx, |card, cx| card.set_notify(false, cx));
    let call = ask(cx, "echo four");
    assert!(cx.delivered_system_notifications().is_empty());
    stage.broker.stop_all();
    stage.reply(cx, call).error();
    stage.hang_up(agent);
}

fn inside(inner: Bounds<Pixels>, outer: Bounds<Pixels>) -> bool {
    let slack = px(0.5);
    inner.left() >= outer.left() - slack
        && inner.top() >= outer.top() - slack
        && inner.right() <= outer.right() + slack
        && inner.bottom() <= outer.bottom() + slack
}

#[gpui_kit::test]
fn nothing_overlaps_or_leaves_the_window_at_any_width(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    let long = "Сервер с очень длинным названием для проверки переносов";
    stage.set_hosts(
        cx,
        vec![
            stage.host("shop", long, AgentAccess::Ask),
            stage.host("lab", "Стенд", AgentAccess::Allow),
        ],
    );
    let agent = stage.agent("Агент с длинным именем, которое не помещается в строку");
    let command = "journalctl --unit shop-backend.service --since yesterday --no-pager | grep -i \
                   error | tail -n 200";
    let rule = stage.start(&agent, "run_command", run("shop", command, "правило"));
    stage.card_up(cx, "request-always");
    stage.click(cx, "request-always");
    stage.reply(cx, rule).json();
    let call = stage.start(
        &agent,
        "run_command",
        run(
            "shop",
            command,
            "Хочу посмотреть ошибки за сутки и понять, что сломалось после выкладки",
        ),
    );
    // The rule covers it, so ask something else to keep a card on screen.
    stage.reply(cx, call).json();
    let other = format!("{command} --lines=1");
    let call = stage.start(
        &agent,
        "run_command",
        json!({"host": "shop", "command": other, "reason": "Хочу посмотреть ошибки за сутки и \
               понять, что сломалось после выкладки"}),
    );
    stage.card_up(cx, "request-always");
    let rule_id = stage
        .agents
        .read_with(cx, |agents, _| agents.rules()[0].id.clone());
    let revoke: &'static str = Box::leak(format!("rule-revoke-{rule_id}").into_boxed_str());
    let row: &'static str = Box::leak(format!("rule-{rule_id}").into_boxed_str());

    for (width, height) in [(1180., 740.), (800., 600.), (520., 420.), (380., 360.)] {
        cx.simulate_window_resize(stage.window.into(), size(px(width), px(height)));
        stage.frame(cx);
        let view = Bounds::new(Default::default(), size(px(width), px(height)));
        let card = stage.bounds(cx, "agent-card");
        assert!(inside(card, view), "card {card:?} at {width}x{height}");

        let buttons =
            ["request-always", "request-deny", "request-allow"].map(|id| stage.bounds(cx, id));
        for (at, button) in buttons.iter().enumerate() {
            assert!(
                inside(*button, card),
                "button {at} {button:?} in {card:?} at {width}"
            );
            assert!(
                button.size.width > px(40.),
                "button {at} is squeezed at {width}"
            );
            for other in &buttons[at + 1..] {
                assert!(!button.intersects(other), "buttons overlap at {width}");
            }
        }

        let page = stage.bounds(cx, "agents-page");
        assert!(inside(page, view), "page {page:?} at {width}");
        for id in [
            "agents-stop",
            "agents-connect",
            "agent-on-0",
            "agent-host-shop",
            row,
            "journal-0",
        ] {
            let bounds = stage.bounds(cx, id);
            assert!(
                bounds.left() >= page.left() - px(0.5) && bounds.right() <= page.right() + px(0.5),
                "{id} {bounds:?} leaves the page {page:?} at {width}"
            );
        }
        let stop = stage.bounds(cx, "agents-stop");
        let connect = stage.bounds(cx, "agents-connect");
        assert!(
            !stop.intersects(&connect),
            "header buttons overlap at {width}"
        );
        assert!(
            inside(stage.bounds(cx, revoke), stage.bounds(cx, row)),
            "revoke at {width}"
        );
    }
    stage.click(cx, "request-deny");
    stage.reply(cx, call).error();
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn a_second_window_says_that_agents_go_to_the_first(cx: &mut TestAppContext) {
    let first = open(
        cx,
        Setup {
            listen: true,
            ..ready()
        },
    );
    assert!(
        first
            .agents
            .read_with(cx, |agents, _| agents.problem().is_none())
    );
    assert!(!first.shows(cx, "agents-problem"));

    // The same data folder, as when Boxfish is started twice.
    let data = first.dir.path().join("data");
    let config = AgentsConfig {
        listen: Some(Endpoint::for_data_dir(&data).unwrap()),
        dir: Some(data),
        exe: "boxfish.exe".into(),
        known_hosts: None,
        ssh_dir: None,
        use_agent: false,
        secrets: None,
        limits: Limits::default(),
        clock: Default::default(),
        telegram: None,
    };
    let second = cx.new(|cx| Agents::new(config, Vec::new(), cx));
    let problem = second.read_with(cx, |agents, _| agents.problem().cloned());
    assert!(problem.is_some_and(|text| text.contains("другое окно")));
}

#[gpui_kit::test]
fn requests_that_waited_before_the_card_was_built_are_shown(cx: &mut TestAppContext) {
    let stage = open(cx, ready());
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Ask)]);
    let agent = stage.agent("Claude Code");
    let call = stage.start(&agent, "run_command", run("shop", "echo-both", ""));
    stage.wait(cx, "the request", |cx| stage.waiting(cx) == 1);
    assert!(matches!(
        stage.agents.read_with(cx, |agents, _| agents.waiting()[0].clone()),
        Waiting::Request(request) if request.subject == "echo-both"
    ));
    // The agent leaves: its request leaves the screen with it.
    stage.hang_up(agent);
    stage.wait(cx, "the card to go", |cx| stage.waiting(cx) == 0);
    assert!(!stage.shows(cx, "agent-card"));
    let _ = stage
        .runtime
        .block_on(async { tokio::time::timeout(Duration::from_secs(20), call).await });
    let _ = &stage.page;
}

fn about(host: &str, container: &str) -> Value {
    json!({"host": host, "container": container, "reason": "Покупки не открываются"})
}

fn docker(cx: &mut TestAppContext, access: AgentAccess) -> Stage {
    let stage = open(cx, ready());
    stage.server.state.docker.lock().unwrap().demo();
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", access)]);
    stage
}

#[gpui_kit::test]
fn a_log_card_names_the_container_and_its_rule_can_be_revoked(cx: &mut TestAppContext) {
    let stage = docker(cx, AgentAccess::Ask);
    let agent = stage.agent("Claude Code");

    let call = stage.start(&agent, "docker_logs", about("shop", "shop-api"));
    stage.card_up(cx, "request-always");
    assert_eq!(
        stage.label(cx, "card-title").as_deref(),
        Some("Агент просит прочитать логи")
    );
    assert_eq!(
        stage.label(cx, "request-container").as_deref(),
        Some("shop-api")
    );
    let state = stage.label(cx, "request-state").unwrap();
    assert!(state.starts_with("проект shop, "), "{state}");
    let command = stage.label(cx, "request-subject").unwrap();
    assert!(command.starts_with("docker logs --timestamps --tail 200 "));
    let id = command.rsplit(' ').next().unwrap();
    assert!(id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(
        stage.label(cx, "request-always").as_deref(),
        Some("Всегда для shop-api")
    );
    assert_eq!(
        stage.label(cx, "request-allow").as_deref(),
        Some("Разрешить")
    );
    assert!(!stage.shows(cx, "request-after"));
    stage.click(cx, "request-always");
    stage.reply(cx, call).json();

    let rule = stage
        .agents
        .read_with(cx, |agents, _| agents.rules()[0].clone());
    let row: &'static str = Box::leak(format!("rule-{}", rule.id).into_boxed_str());
    let revoke: &'static str = Box::leak(format!("rule-revoke-{}", rule.id).into_boxed_str());
    assert_eq!(
        stage.label(cx, row).as_deref(),
        Some("Магазин: логи контейнера shop-api")
    );

    stage.click(cx, revoke);
    stage.frame(cx);
    assert!(stage.shows(cx, "agents-no-rules"));
    let call = stage.start(&agent, "docker_logs", about("shop", "shop-api"));
    stage.card_up(cx, "request-deny");
    stage.click(cx, "request-deny");
    stage.reply(cx, call).error();
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn a_change_of_a_container_asks_every_time_and_says_what_follows(cx: &mut TestAppContext) {
    let stage = docker(cx, AgentAccess::Allow);
    let agent = stage.agent("Claude Code");

    for (action, title, button) in [
        ("restart", "перезапустить", "Перезапустить"),
        ("stop", "остановить", "Остановить"),
        ("start", "запустить", "Запустить"),
    ] {
        let mut arguments = about("shop", "shop-api");
        arguments["action"] = action.into();
        let call = stage.start(&agent, "docker_action", arguments);
        stage.card_up(cx, "request-allow");
        let title = format!("Агент просит {title} контейнер");
        assert_eq!(stage.label(cx, "card-title"), Some(title));
        assert_eq!(stage.label(cx, "request-allow").as_deref(), Some(button));
        let command = stage.label(cx, "request-subject").unwrap();
        assert!(
            command.starts_with(&format!("docker {action} ")),
            "{command}"
        );
        assert_eq!(
            stage.label(cx, "request-after").as_deref(),
            Some("После этого агент получит состояние и последние 20 строк логов")
        );
        assert!(!stage.shows(cx, "request-always"));
        stage.click(cx, "request-deny");
        stage.reply(cx, call).error();
    }
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn production_logs_have_no_always_button(cx: &mut TestAppContext) {
    let stage = docker(cx, AgentAccess::Ask);
    let mut live = stage.host("shop", "Магазин", AgentAccess::Ask);
    live.environment = Environment::Production;
    stage.set_hosts(cx, vec![live]);
    let agent = stage.agent("Claude Code");

    let call = stage.start(&agent, "docker_logs", about("shop", "shop-api"));
    stage.card_up(cx, "request-allow");
    assert!(!stage.shows(cx, "request-always"));
    stage.click(cx, "request-deny");
    stage.reply(cx, call).error();
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn a_notification_about_a_container_names_neither_it_nor_the_command(cx: &mut TestAppContext) {
    let stage = docker(cx, AgentAccess::Allow);
    cx.update(|cx| cx.set_app_identity("Boxfish.Test", "Boxfish"));
    let agent = stage.agent("Claude Code");
    VisualTestContext::from_window(stage.window.into(), cx).deactivate_window();
    cx.run_until_parked();

    let mut arguments = about("shop", "shop-api");
    arguments["action"] = "restart".into();
    let call = stage.start(&agent, "docker_action", arguments);
    stage.card_up(cx, "request-deny");
    let out = cx.delivered_system_notifications();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].title, "Агент просит перезапустить контейнер");
    let text = format!("{out:?}");
    assert!(!text.contains("shop-api") && !text.contains("docker") && !text.contains("Покупки"));
    stage.click(cx, "request-deny");
    stage.reply(cx, call).error();
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn the_card_says_that_the_system_asks_and_lets_other_requests_pass(cx: &mut TestAppContext) {
    let store = FakeStore::new(Mood::Silent).with("shop", Secret::Password, PASSWORD);
    let stage = open(
        cx,
        Setup {
            secrets: Some(store.clone()),
            ..ready()
        },
    );
    let mut shop = stage.host("shop", "Магазин", AgentAccess::Allow);
    shop.auth = AuthMethod::Password;
    let blog = stage.host("blog", "Блог", AgentAccess::Ask);
    stage.set_hosts(cx, vec![shop, blog]);
    let agent = stage.agent("Claude Code");
    let stuck = stage.start(&agent, "run_command", run("shop", "echo-both", ""));
    stage.card_up(cx, "question-store");
    let title = stage.label(cx, "card-title");
    assert_eq!(title.as_deref(), Some(waits_text()));
    // The answer is given to the system.
    assert!(!stage.shows(cx, "question-ok"));
    assert!(stage.shows(cx, "question-cancel"));

    // What can be answered here comes first, and needs no store.
    let call = stage.start(&agent, "run_command", run("blog", "echo-both", ""));
    stage.card_up(cx, "request-subject");
    stage.arm(cx);
    stage.click(cx, "request-allow");
    assert_eq!(stage.reply(cx, call).json()["exit_code"], 3);
    stage.card_up(cx, "question-store");
    store.turn(Mood::Answers);
    assert_eq!(stage.reply(cx, stuck).json()["exit_code"], 3);
    stage.wait(cx, "the card to go", |cx| !stage.shows(cx, "agent-card"));

    stage.hang_up(agent);
}

/// Kept in memory: the test touches nothing of the system.
#[derive(Default)]
struct Memory(std::sync::Mutex<Option<String>>);

/// The entry is there, and the person says no the first time.
#[derive(Default)]
struct Guarded {
    memory: Memory,
    allows: AtomicBool,
}

impl boxfish_telegram::Vault for Guarded {
    fn load(&self) -> Result<Option<String>, ()> {
        match self.allows.load(SeqCst) {
            true => self.memory.load(),
            false => Err(()),
        }
    }

    fn save(&self, text: &str) -> Result<(), ()> {
        self.memory.save(text)
    }

    fn delete(&self) -> Result<(), ()> {
        self.memory.delete()
    }
}

#[gpui_kit::test]
fn a_refused_connection_to_telegram_is_not_offered_anew(cx: &mut TestAppContext) {
    let bot = fake::Fake::start("1:x");
    let vault = std::sync::Arc::new(Guarded::default());
    let saved = json!({
        "token": "424242:AAinventedTokenForTestsOnly_0123456", "person": 777,
        "bot": "test_boxfish_bot", "computer": "desk", "send": false, "away_only": true,
    });
    *vault.memory.0.lock().unwrap() = Some(saved.to_string());
    let mut config = local_telegram(&bot, Default::default(), Default::default());
    config.vault = vault.clone();
    let stage = open(
        cx,
        Setup {
            telegram: Some(config),
            ..ready()
        },
    );
    stage.wait(cx, "the refusal", |cx| {
        stage.shows(cx, "agents-telegram-problem")
    });
    stage.click(cx, "agents-telegram");
    stage.wait(cx, "the dialog", |cx| stage.shows(cx, "telegram-retry"));
    assert!(!stage.shows(cx, "telegram-token"));
    vault.allows.store(true, SeqCst);
    stage.click(cx, "telegram-retry");
    stage.wait(cx, "the connection", |cx| {
        stage.shows(cx, "telegram-connected")
    });
    assert_eq!(*vault.memory.0.lock().unwrap(), Some(saved.to_string()));
}

impl boxfish_telegram::Vault for Memory {
    fn load(&self) -> Result<Option<String>, ()> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn save(&self, text: &str) -> Result<(), ()> {
        *self.0.lock().unwrap() = Some(text.into());
        Ok(())
    }

    fn delete(&self) -> Result<(), ()> {
        *self.0.lock().unwrap() = None;
        Ok(())
    }
}

#[gpui_kit::test]
fn telegram_is_connected_from_the_page_and_answers_a_request(cx: &mut TestAppContext) {
    const TOKEN: &str = "424242:AAinventedTokenForTestsOnly_0123456";
    let bot = fake::Fake::start(TOKEN);
    let vault = std::sync::Arc::new(Memory::default());
    let away = std::sync::Arc::new(AtomicBool::new(false));
    let config = local_telegram(&bot, vault.clone(), away.clone());
    let stage = open(
        cx,
        Setup {
            telegram: Some(config),
            ..ready()
        },
    );
    stage.set_hosts(cx, vec![stage.host("shop", "Магазин", AgentAccess::Ask)]);

    stage.click(cx, "agents-telegram");
    stage.wait(cx, "the dialog", |cx| stage.shows(cx, "telegram-token"));
    type_into(&stage, cx, "telegram-token", "nonsense");
    stage.click(cx, "telegram-next");
    stage.wait(cx, "the refusal", |cx| stage.shows(cx, "telegram-problem"));
    type_into(&stage, cx, "telegram-token", TOKEN);
    stage.click(cx, "telegram-next");
    stage.wait(cx, "the code", |cx| stage.shows(cx, "telegram-code"));
    let code = stage.label(cx, "telegram-code").unwrap().replace(' ', "");
    bot.say(777, 777, "private", &code);
    stage.wait(cx, "the connection", |cx| {
        stage.shows(cx, "telegram-connected")
    });
    let connected = stage.label(cx, "telegram-connected").unwrap();
    assert!(connected.contains("@test_boxfish_bot"), "{connected}");
    stage.click(cx, "telegram-test");
    stage.wait(cx, "the test message", |cx| {
        stage.shows(cx, "telegram-tested")
    });
    stage.click(cx, "telegram-done");

    let agent = stage.agent("claude-code");
    let mut arguments = run("shop", "echo-both", "look");
    arguments["role"] = "orchestrator".into();
    let call = stage.start(&agent, "run_command", arguments);
    stage.wait(cx, "the card", |cx| stage.shows(cx, "card-claims"));
    assert_eq!(
        stage.label(cx, "card-claims").unwrap(),
        "По словам агента: роль «orchestrator»"
    );
    wait_for_line(
        &stage,
        cx,
        "Придёт в Telegram, когда отойдёшь от компьютера",
    );
    away.store(true, SeqCst);
    wait_for_line(&stage, cx, "Отправлено в Telegram");
    let message = bot.messages().pop().unwrap();
    bot.press(
        777,
        777,
        "private",
        message.id,
        &message.button("Отклонить"),
    );
    // The phone's answer takes the card away without a click here.
    stage.wait(cx, "the answer", |cx| !stage.shows(cx, "card-claims"));
    let reply = stage.reply(cx, call);
    assert!(reply.error().contains("denied"));

    bot.fail_always("sendMessage", 403, json!({"ok": false, "error_code": 403}));
    stage.click(cx, "agents-telegram");
    stage.click(cx, "telegram-test");
    stage.wait(cx, "the problem", |cx| {
        stage.shows(cx, "agents-telegram-problem")
    });
    bot.heal();
    stage.click(cx, "telegram-disconnect");
    stage.wait(cx, "the first step", |cx| stage.shows(cx, "telegram-token"));
    assert_eq!(*vault.0.lock().unwrap(), None);
}

fn local_telegram(
    bot: &fake::Fake,
    vault: std::sync::Arc<Memory>,
    away: std::sync::Arc<AtomicBool>,
) -> boxfish_telegram::Config {
    let mut config = boxfish_telegram::Config::system().local(bot.port);
    config.vault = vault;
    config.away = std::sync::Arc::new(move || away.load(SeqCst));
    config.computer = "test-computer".into();
    config.timing.tick = Duration::from_millis(20);
    config.timing.retry = Duration::from_millis(25);
    config
}

fn wait_for_line(stage: &Stage, cx: &mut TestAppContext, line: &str) {
    stage.wait(cx, line, |cx| {
        stage.shows(cx, "card-phone") && stage.label(cx, "card-phone").as_deref() == Some(line)
    });
}

#[gpui_kit::test]
fn the_code_for_telegram_is_copied_bare(cx: &mut TestAppContext) {
    const TOKEN: &str = "424242:AAinventedTokenForTestsOnly_0123456";
    let bot = fake::Fake::start(TOKEN);
    let config = local_telegram(&bot, Default::default(), Default::default());
    let stage = open(
        cx,
        Setup {
            telegram: Some(config),
            ..ready()
        },
    );
    let ask_for_code = |cx: &mut TestAppContext| {
        type_into(&stage, cx, "telegram-token", TOKEN);
        stage.click(cx, "telegram-next");
        stage.wait(cx, "the code", |cx| stage.shows(cx, "telegram-code"));
        stage.label(cx, "telegram-code").unwrap()
    };
    let button = |cx: &mut TestAppContext| {
        stage.frame(cx);
        stage.label(cx, "telegram-copy").unwrap()
    };
    let pass = |cx: &mut TestAppContext, ms| {
        cx.executor().advance_clock(Duration::from_millis(ms));
    };
    stage.click(cx, "agents-telegram");
    stage.wait(cx, "the dialog", |cx| stage.shows(cx, "telegram-token"));
    let shown = ask_for_code(cx);
    assert_eq!(button(cx), "Копировать код");

    stage.click(cx, "telegram-copy");
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    let copied = copied.unwrap();
    assert_eq!(copied, shown.replace(' ', ""));
    assert!(copied.len() == 6 && copied.bytes().all(|b| b.is_ascii_digit()));
    assert_eq!(button(cx), "Скопировано");
    pass(cx, 1900);
    assert_eq!(button(cx), "Скопировано");
    pass(cx, 200);
    assert_eq!(button(cx), "Копировать код");

    // A second click starts the two seconds again.
    stage.click(cx, "telegram-copy");
    pass(cx, 1500);
    stage.click(cx, "telegram-copy");
    pass(cx, 1500);
    assert_eq!(button(cx), "Скопировано");
    pass(cx, 600);
    assert_eq!(button(cx), "Копировать код");

    // Another code has not been copied.
    stage.click(cx, "telegram-copy");
    stage.click(cx, "telegram-back");
    stage.wait(cx, "the first step", |cx| stage.shows(cx, "telegram-token"));
    ask_for_code(cx);
    assert_eq!(button(cx), "Копировать код");
}

#[gpui_kit::test]
fn the_card_of_a_question_says_it_too(cx: &mut TestAppContext) {
    const TOKEN: &str = "424242:AAinventedTokenForTestsOnly_0123456";
    let bot = fake::Fake::start(TOKEN);
    let away = std::sync::Arc::new(AtomicBool::new(false));
    let config = local_telegram(&bot, Default::default(), away.clone());
    let stage = open(
        cx,
        Setup {
            telegram: Some(config),
            ..Setup::default()
        },
    );
    let mut host = stage.host("shop", "Магазин", AgentAccess::Allow);
    host.auth = AuthMethod::Password;
    stage.set_hosts(cx, vec![host]);
    let agent = stage.agent("claude-code");
    let call = stage.start(&agent, "run_command", run("shop", "echo-both", ""));
    stage.card_up(cx, "question-fingerprint");
    assert!(!stage.shows(cx, "card-phone"), "Telegram is not connected");

    stage.click(cx, "agents-telegram");
    stage.wait(cx, "the dialog", |cx| stage.shows(cx, "telegram-token"));
    type_into(&stage, cx, "telegram-token", TOKEN);
    stage.click(cx, "telegram-next");
    stage.wait(cx, "the code", |cx| stage.shows(cx, "telegram-code"));
    let code = stage.label(cx, "telegram-code").unwrap().replace(' ', "");
    bot.say(777, 777, "private", &code);
    stage.wait(cx, "the connection", |cx| {
        stage.shows(cx, "telegram-connected")
    });
    stage.click(cx, "telegram-done");

    wait_for_line(
        &stage,
        cx,
        "Придёт в Telegram, когда отойдёшь от компьютера",
    );
    away.store(true, SeqCst);
    wait_for_line(&stage, cx, "Отправлено в Telegram");
    stage.click(cx, "question-cancel");
    stage.reply(cx, call).error();
    stage.hang_up(agent);
}
