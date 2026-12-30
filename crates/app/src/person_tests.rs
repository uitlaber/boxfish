//! Confirming the person. The question of macOS is never asked here: a script
//! stands in for it.

use crate::{
    agents_tests::{Agent, card_up, change, click, label, run, with_access},
    app::View,
    docker_tests::{docker_server, done, id_of, open_log, wait_shown},
    person::{FRESH, Method, Refusal, Reply},
    session_tests::{
        common::TestServer, connect, log_in, see, server_host, type_line, type_password, wait,
        wait_for_password_question,
    },
    settings::Section,
    tests::{Opened, host, open, open_with},
    tools_tests::{box_id, dialog_open, files_server, lines, press, shown},
};
use boxfish_agents::GUARD;
use boxfish_core::{
    model::{AgentAccess, Environment, Host, Snippet},
    store::Store,
};
use boxfish_mcp::{DecisionError, Pass};
use gpui_kit::{TestAppContext, px, size, test::TestWindowExt as _};
use std::{
    any::Any,
    cell::{Cell, RefCell},
    rc::Rc,
    sync::atomic::Ordering::SeqCst,
    time::Duration,
};

struct Asked {
    what: String,
    reply: Option<Reply>,
    gone: Rc<Cell<bool>>,
}

/// The questions so far, the last one open until it is answered.
#[derive(Default)]
struct Script(RefCell<Vec<Asked>>);

/// Says when the question was called off.
struct Shown(Rc<Cell<bool>>);

impl Drop for Shown {
    fn drop(&mut self) {
        self.0.set(true);
    }
}

impl Method for Rc<Script> {
    fn ask(&self, what: &str, reply: Reply) -> Box<dyn Any> {
        let gone = Rc::new(Cell::new(false));
        self.0.borrow_mut().push(Asked {
            what: what.into(),
            reply: Some(reply),
            gone: gone.clone(),
        });
        Box::new(Shown(gone))
    }
}

impl Script {
    fn of(opened: &Opened, cx: &mut TestAppContext) -> Rc<Self> {
        let script = Rc::new(Self::default());
        let person = opened.read(cx, |app| app.person.clone());
        person.update(cx, |person, _| person.method = Rc::new(script.clone()));
        script
    }

    fn count(&self) -> usize {
        self.0.borrow().len()
    }

    fn last(&self) -> String {
        self.0.borrow().last().unwrap().what.clone()
    }

    fn called_off(&self) -> bool {
        self.0.borrow().last().unwrap().gone.get()
    }

    /// Answers the last question from another thread, as macOS does.
    fn answer(&self, cx: &mut TestAppContext, answer: Result<(), Refusal>) {
        let reply = self.0.borrow_mut().last_mut().unwrap().reply.take();
        let reply = reply.expect("the question is open");
        std::thread::spawn(move || reply.answer(answer))
            .join()
            .unwrap();
        cx.run_until_parked();
    }
}

fn production(mut host: Host) -> Host {
    host.set_environment(Environment::Production);
    host
}

fn problem(opened: &Opened, cx: &mut TestAppContext) -> String {
    opened.read(cx, |app| {
        app.problem.clone().unwrap_or_default().to_string()
    })
}

// ---- snippets ----

/// A production host with a snippet, its terminal and the panel beside it.
fn at_work(cx: &mut TestAppContext) -> (TestServer, Opened, Rc<Script>) {
    let server = files_server();
    let mut host = production(server_host(&box_id(), "Касса", &server));
    host.snippets = vec![Snippet {
        id: "up".into(),
        name: "Аптайм".into(),
        command: "uptime".into(),
    }];
    let opened = open_with(cx, vec![host], |settings| settings.confirm_person = true);
    let script = Script::of(&opened, cx);
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    click(&opened, cx, "pane-snippets");
    (server, opened, script)
}

/// ▷ and "Выполнить" in the question of Boxfish.
fn play(opened: &Opened, cx: &mut TestAppContext) {
    click(opened, cx, "snippet-run:up");
    assert!(dialog_open(opened, cx));
    click(opened, cx, "snippet-run");
    wait(opened, cx, "the question to close", |opened, cx| {
        !dialog_open(opened, cx)
    });
}

/// Ends the line on the terminal and tells whether the snippet was on it.
fn ran(opened: &Opened, cx: &mut TestAppContext, server: &TestServer) -> bool {
    let before = lines(server).len();
    let terminal = see(opened, cx, 0, |tab| tab.terminal.clone());
    terminal.update(cx, |terminal, cx| terminal.input(b"\n".to_vec(), cx));
    wait(opened, cx, "the line", |_, _| lines(server).len() > before);
    match lines(server).last().unwrap().trim_end() {
        "" => false,
        line => {
            assert_eq!(line, "uptime");
            true
        }
    }
}

#[gpui_kit::test]
fn a_snippet_is_confirmed_once_in_five_minutes(cx: &mut TestAppContext) {
    let (server, opened, script) = at_work(cx);
    // Putting it on the prompt runs nothing and asks nothing.
    click(&opened, cx, "snippet-body:up");
    assert_eq!(script.count(), 0);
    assert!(ran(&opened, cx, &server));

    // The question of Boxfish comes first, then the one of the system.
    click(&opened, cx, "snippet-run:up");
    assert_eq!(script.count(), 0);
    click(&opened, cx, "snippet-run");
    assert_eq!(script.count(), 1);
    assert_eq!(script.last(), "выполнить сниппет на боевом сервере «Касса»");
    assert!(!ran(&opened, cx, &server));
    script.answer(cx, Ok(()));
    assert!(ran(&opened, cx, &server));

    cx.executor().advance_clock(FRESH - Duration::from_secs(10));
    play(&opened, cx);
    assert_eq!(script.count(), 1);
    assert!(ran(&opened, cx, &server));

    // The time runs from the answer, not from the last snippet.
    cx.executor().advance_clock(Duration::from_secs(11));
    play(&opened, cx);
    assert_eq!(script.count(), 2);
    assert!(!ran(&opened, cx, &server));
    script.answer(cx, Ok(()));
    assert!(ran(&opened, cx, &server));

    // Sleep, a locked screen or another program in front end it at once.
    let person = opened.read(cx, |app| app.person.clone());
    person.update(cx, |person, _| person.left());
    play(&opened, cx);
    assert_eq!(script.count(), 3);
    // Also when they come while the question is open.
    person.update(cx, |person, _| person.left());
    script.answer(cx, Ok(()));
    assert!(ran(&opened, cx, &server));
    play(&opened, cx);
    assert_eq!(script.count(), 4);
}

#[gpui_kit::test]
fn a_snippet_does_not_run_without_a_yes(cx: &mut TestAppContext) {
    let (server, opened, script) = at_work(cx);
    let refusals = [
        Refusal::Cancelled,
        Refusal::Failed,
        Refusal::NoPassword,
        Refusal::Interrupted,
        Refusal::Unavailable,
    ];
    for refusal in refusals {
        play(&opened, cx);
        script.answer(cx, Err(refusal));
        assert_eq!(
            problem(&opened, cx),
            format!("Сниппет не выполнен на «Касса»: {}.", refusal.text())
        );
        assert!(!ran(&opened, cx, &server));
    }
    assert_eq!(script.count(), refusals.len());

    // The system forgot to answer at all.
    play(&opened, cx);
    script.0.borrow_mut().last_mut().unwrap().reply = None;
    cx.run_until_parked();
    assert!(problem(&opened, cx).contains(Refusal::Unavailable.text()));
    assert!(!ran(&opened, cx, &server));
}

#[gpui_kit::test]
fn two_quick_clicks_ask_and_run_once(cx: &mut TestAppContext) {
    let (server, opened, script) = at_work(cx);
    play(&opened, cx);
    play(&opened, cx);
    assert_eq!(script.count(), 1);
    assert!(problem(&opened, cx).contains(Refusal::Busy.text()));
    script.answer(cx, Ok(()));
    assert!(ran(&opened, cx, &server));
    assert!(!ran(&opened, cx, &server));
}

#[gpui_kit::test]
fn a_late_yes_does_not_reach_another_shell_or_host(cx: &mut TestAppContext) {
    let (server, opened, script) = at_work(cx);
    // The snippet is edited meanwhile: what was shown is what runs.
    play(&opened, cx);
    change(&opened, cx, &box_id(), |host| {
        host.snippets[0].command = "reboot".into()
    });
    script.answer(cx, Ok(()));
    assert!(ran(&opened, cx, &server));

    let person = opened.read(cx, |app| app.person.clone());
    person.update(cx, |person, _| person.forget());
    play(&opened, cx);
    change(&opened, cx, &box_id(), |host| host.name = "Витрина".into());
    script.answer(cx, Ok(()));
    assert!(problem(&opened, cx).contains("хост за это время изменился"));
    assert!(!ran(&opened, cx, &server));

    // The connection was lost and made again under the question.
    person.update(cx, |person, _| person.forget());
    play(&opened, cx);
    let shell = see(&opened, cx, 0, |tab| tab.shell_since());
    server.state.kill_connections();
    wait(&opened, cx, "the loss", |opened, cx| {
        see(opened, cx, 0, |tab| !tab.is_live())
    });
    cx.executor().advance_clock(Duration::from_secs(5));
    type_password(&opened, cx, 0);
    assert_ne!(see(&opened, cx, 0, |tab| tab.shell_since()), shell);
    script.answer(cx, Ok(()));
    assert!(problem(&opened, cx).contains("переподключился"));
    assert!(!ran(&opened, cx, &server));
}

// ---- containers ----

#[gpui_kit::test]
fn a_container_is_not_touched_without_a_yes(cx: &mut TestAppContext) {
    let server = docker_server();
    let host = production(server_host(&box_id(), "Касса", &server));
    let opened = open_with(cx, vec![host], |settings| settings.confirm_person = true);
    let script = Script::of(&opened, cx);
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    click(&opened, cx, "pane-docker");
    let failed = |why: &str| format!("Команда Docker не выполнена на «Касса»: {why}.");

    // Every action is confirmed, a start as well.
    open_log(&opened, cx, "old-report");
    wait_shown(&opened, cx, "docker-start");
    click(&opened, cx, "docker-start");
    click(&opened, cx, "docker-confirm");
    assert_eq!(script.count(), 1);
    assert_eq!(
        script.last(),
        "управлять контейнерами на боевом сервере «Касса»"
    );
    script.answer(cx, Err(Refusal::Cancelled));
    assert_eq!(problem(&opened, cx), failed(Refusal::Cancelled.text()));

    open_log(&opened, cx, "shop-web");
    for button in ["docker-stop", "docker-restart"] {
        wait_shown(&opened, cx, button);
        click(&opened, cx, button);
        click(&opened, cx, "docker-confirm");
        script.answer(cx, Err(Refusal::Failed));
        assert_eq!(problem(&opened, cx), failed(Refusal::Failed.text()));
    }
    assert_eq!(script.count(), 3);

    // A yes for a host that has changed meanwhile is of no use.
    click(&opened, cx, "docker-stop");
    click(&opened, cx, "docker-confirm");
    change(&opened, cx, &box_id(), |host| host.name = "Витрина".into());
    script.answer(cx, Ok(()));
    assert!(problem(&opened, cx).contains("хост за это время изменился"));
    assert!(done(&server).is_empty());

    let person = opened.read(cx, |app| app.person.clone());
    person.update(cx, |person, _| person.forget());
    click(&opened, cx, "docker-stop");
    click(&opened, cx, "docker-confirm");
    assert!(done(&server).is_empty());
    script.answer(cx, Ok(()));
    wait(&opened, cx, "the stop", |_, _| !done(&server).is_empty());
    assert_eq!(
        done(&server),
        [format!("docker stop {}", id_of(&server, "shop-web"))]
    );
}

// ---- agents ----

struct Desk {
    _server: TestServer,
    opened: Opened,
    script: Rc<Script>,
    agent: Agent,
}

fn desk(cx: &mut TestAppContext) -> Desk {
    let server = files_server();
    let host = with_access(
        production(server_host(&box_id(), "Касса", &server)),
        AgentAccess::Ask,
    );
    let opened = open_with(cx, vec![host], |settings| settings.confirm_person = true);
    let script = Script::of(&opened, cx);
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    let agent = Agent::join(&opened, cx);
    Desk {
        _server: server,
        opened,
        script,
        agent,
    }
}

fn waiting(opened: &Opened, cx: &mut TestAppContext) -> usize {
    opened
        .read(cx, |app| app.agents.clone())
        .read_with(cx, |agents, _| agents.waiting().len())
}

#[gpui_kit::test]
fn every_request_of_an_agent_is_confirmed(cx: &mut TestAppContext) {
    let desk = desk(cx);
    let (opened, script) = (&desk.opened, &desk.script);
    // A snippet was confirmed a moment ago: that is not for agents.
    let person = opened.read(cx, |app| app.person.clone());
    let yes = person.update(cx, |person, cx| person.ask_at_times("проверить", cx));
    script.answer(cx, Ok(()));
    drop(yes);

    for round in 0..2 {
        let call = desk.agent.start("run_command", run("Касса", "echo-both"));
        card_up(opened, cx);
        click(opened, cx, "request-allow");
        // A second click while the question is open asks nothing new.
        click(opened, cx, "request-allow");
        assert_eq!(script.count(), 2 + round);
        assert_eq!(
            script.last(),
            "разрешить агенту выполнить команду на боевом сервере «Касса»"
        );
        assert_eq!(
            label(opened, cx, "request-allow").as_deref(),
            Some("Жду подтверждения…")
        );
        assert!(!call.is_finished());
        script.answer(cx, Ok(()));
        assert!(desk.agent.reply(opened, cx, call).0);
    }
}

#[gpui_kit::test]
fn a_refused_request_keeps_waiting_and_deny_needs_no_question(cx: &mut TestAppContext) {
    let desk = desk(cx);
    let (opened, script) = (&desk.opened, &desk.script);
    let call = desk.agent.start("run_command", run("Касса", "echo-both"));
    card_up(opened, cx);
    for refusal in [Refusal::Cancelled, Refusal::Failed, Refusal::Unavailable] {
        click(opened, cx, "request-allow");
        script.answer(cx, Err(refusal));
        assert_eq!(
            label(opened, cx, "request-unconfirmed").unwrap(),
            format!("Не разрешено: {}. Запрос ещё ждёт ответа.", refusal.text())
        );
        assert_eq!(waiting(opened, cx), 1);
        assert!(!call.is_finished());
    }

    // No other way to allow goes around the question.
    let agents = opened.read(cx, |app| app.agents.clone());
    let broker = agents.read_with(cx, |agents, _| agents.broker().clone());
    let id = broker.pending()[0].id;
    assert_eq!(broker.approve(id), Err(DecisionError::Unconfirmed));
    let always = agents.update(cx, |agents, cx| agents.allow_always(id, cx));
    assert_eq!(always, Err(DecisionError::Production));
    let asked = script.count();
    agents
        .update(cx, |agents, cx| agents.approve(id, cx))
        .unwrap();
    assert_eq!(script.count(), asked + 1);
    cx.run_until_parked();
    assert!(!call.is_finished());

    // "Отклонить" works at once and takes the open question away.
    assert!(!script.called_off());
    click(opened, cx, "request-deny");
    assert_eq!(script.count(), asked + 1);
    assert!(script.called_off());
    script.answer(cx, Ok(()));
    assert!(!desk.agent.reply(opened, cx, call).0);
    assert_eq!(waiting(opened, cx), 0);
}

#[gpui_kit::test]
fn a_late_yes_allows_nothing(cx: &mut TestAppContext) {
    let desk = desk(cx);
    let (opened, script) = (&desk.opened, &desk.script);
    let agents = opened.read(cx, |app| app.agents.clone());
    let ask = |cx: &mut TestAppContext| {
        let call = desk.agent.start("run_command", run("Касса", "echo-both"));
        card_up(opened, cx);
        click(opened, cx, "request-allow");
        call
    };

    // The host points to another server now.
    let call = ask(cx);
    change(opened, cx, &box_id(), |host| host.user = "root".into());
    cx.run_until_parked();
    assert!(script.called_off());
    script.answer(cx, Ok(()));
    let (done, text) = desk.agent.reply(opened, cx, call);
    assert!(!done && text.contains("changed"), "{text}");

    // Renamed: the request may still run, but another name was confirmed.
    let call = ask(cx);
    change(opened, cx, &box_id(), |host| host.name = "Касса 2".into());
    script.answer(cx, Ok(()));
    assert!(
        label(opened, cx, "request-unconfirmed")
            .unwrap()
            .contains("изменился")
    );
    assert!(!call.is_finished());
    change(opened, cx, &box_id(), |host| host.name = "Касса".into());

    // "Остановить всё" asks nothing.
    click(opened, cx, "request-allow");
    let asked = script.count();
    agents.update(cx, |agents, cx| agents.stop_all(cx));
    cx.run_until_parked();
    script.answer(cx, Ok(()));
    assert_eq!(script.count(), asked);
    assert!(!desk.agent.reply(opened, cx, call).0);
    agents.update(cx, |agents, cx| agents.resume(cx));

    // The agent has given up; the yes does not pass to its next request.
    let call = ask(cx);
    call.abort();
    let Desk { agent, .. } = desk;
    drop(agent);
    wait(&desk.opened, cx, "the request to go", |opened, cx| {
        waiting(opened, cx) == 0
    });
    let agent = Agent::join(&desk.opened, cx);
    let call = agent.start("run_command", run("Касса", "echo-both"));
    card_up(&desk.opened, cx);
    desk.script.answer(cx, Ok(()));
    assert_eq!(waiting(&desk.opened, cx), 1);
    assert!(!call.is_finished());
}

/// Chooses an hour on the second step and presses the button that gives it.
fn ask_for_an_hour(opened: &Opened, cx: &mut TestAppContext) {
    click(opened, cx, "request-for-time");
    cx.executor()
        .advance_clock(GUARD + Duration::from_millis(50));
    cx.run_until_parked();
    click(opened, cx, "pass-hour");
    click(opened, cx, "pass-give");
}

fn passes(opened: &Opened, cx: &mut TestAppContext) -> Vec<Pass> {
    opened
        .read(cx, |app| app.agents.clone())
        .read_with(cx, |agents, _| agents.passes())
}

#[gpui_kit::test]
fn a_term_is_given_only_with_a_yes(cx: &mut TestAppContext) {
    let desk = desk(cx);
    let (opened, script) = (&desk.opened, &desk.script);
    let call = desk.agent.start("run_command", run("Касса", "echo-both"));
    card_up(opened, cx);
    ask_for_an_hour(opened, cx);
    assert_eq!(
        script.last(),
        "дать агенту на 1 час полный доступ без вопросов к боевому серверу «Касса»"
    );
    assert_eq!(
        label(opened, cx, "pass-give").as_deref(),
        Some("Жду подтверждения…")
    );
    // Neither another term nor a second click changes what is being asked.
    click(opened, cx, "pass-quarter");
    click(opened, cx, "pass-give");
    assert_eq!(script.count(), 1);

    // Every kind of no gives nothing, and the request waits on.
    for refusal in [Refusal::Cancelled, Refusal::Failed, Refusal::Unavailable] {
        script.answer(cx, Err(refusal));
        assert!(
            label(opened, cx, "request-unconfirmed")
                .unwrap()
                .contains(refusal.text())
        );
        assert!(passes(opened, cx).is_empty());
        assert_eq!(waiting(opened, cx), 1);
        assert!(!call.is_finished());
        click(opened, cx, "pass-give");
    }
    assert_eq!(script.count(), 4);

    script.answer(cx, Ok(()));
    assert!(desk.agent.reply(opened, cx, call).0);
    let given = passes(opened, cx);
    assert_eq!(given.len(), 1);
    assert_eq!(given[0].term, Duration::from_secs(60 * 60));
    // What runs by it asks nobody.
    let call = desk.agent.start("run_command", run("Касса", "echo-both"));
    assert!(desk.agent.reply(opened, cx, call).0);
    assert_eq!(script.count(), 4);
}

#[gpui_kit::test]
fn a_late_yes_gives_no_term(cx: &mut TestAppContext) {
    let desk = desk(cx);
    let (opened, script) = (&desk.opened, &desk.script);
    let call = desk.agent.start("run_command", run("Касса", "echo-both"));
    card_up(opened, cx);
    ask_for_an_hour(opened, cx);
    // Another name than the one that was confirmed.
    change(opened, cx, &box_id(), |host| host.name = "Касса 2".into());
    script.answer(cx, Ok(()));
    assert!(passes(opened, cx).is_empty());
    assert!(!call.is_finished());
    change(opened, cx, &box_id(), |host| host.name = "Касса".into());

    // Another server under the same name.
    click(opened, cx, "pass-give");
    assert_eq!(script.count(), 2);
    change(opened, cx, &box_id(), |host| host.user = "root".into());
    cx.run_until_parked();
    assert!(script.called_off());
    script.answer(cx, Ok(()));
    assert!(!desk.agent.reply(opened, cx, call).0);
    assert!(passes(opened, cx).is_empty());
}

// ---- what turns the question off ----

fn hosts() -> Vec<Host> {
    vec![
        production(host("shop", "Магазин", "shop.example.com", "")),
        host("pi", "Малинка", "192.0.2.40", ""),
    ]
}

fn show_switch(opened: &Opened, cx: &mut TestAppContext) {
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            app.show_view(View::Settings, window, cx);
            app.show_section(Section::Agents, window, cx);
        });
        window.render_frame(cx);
    });
}

fn is_on(opened: &Opened) -> bool {
    let (store, _) = Store::open(opened.dir.path()).unwrap();
    store.settings.confirm_person
}

#[gpui_kit::test]
fn the_switch_itself_is_confirmed_both_ways(cx: &mut TestAppContext) {
    let opened = open(cx, hosts());
    let script = Script::of(&opened, cx);
    show_switch(&opened, cx);
    assert!(shown(&opened, cx, "confirm-person"));
    assert!(!opened.read(cx, |app| app.confirms_person()));

    click(&opened, cx, "confirm-person");
    assert_eq!(script.last(), "включить подтверждение на боевых серверах");
    // The second click finds the question open and changes nothing.
    click(&opened, cx, "confirm-person");
    assert_eq!(script.count(), 1);
    script.answer(cx, Err(Refusal::NoPassword));
    assert!(!is_on(&opened));
    assert!(problem(&opened, cx).starts_with("Подтверждение не включено"));
    click(&opened, cx, "confirm-person");
    script.answer(cx, Ok(()));
    assert!(is_on(&opened));

    click(&opened, cx, "confirm-person");
    assert_eq!(script.last(), "выключить подтверждение на боевых серверах");
    assert!(is_on(&opened));
    script.answer(cx, Err(Refusal::Cancelled));
    assert!(is_on(&opened) && opened.read(cx, |app| app.confirms_person()));
    assert!(problem(&opened, cx).starts_with("Подтверждение осталось включённым"));
    click(&opened, cx, "confirm-person");
    script.answer(cx, Ok(()));
    assert!(!is_on(&opened));
    assert_eq!(script.count(), 4);
}

#[gpui_kit::test]
fn turning_it_off_forgets_the_last_yes(cx: &mut TestAppContext) {
    let opened = open_with(cx, hosts(), |settings| settings.confirm_person = true);
    let script = Script::of(&opened, cx);
    let person = opened.read(cx, |app| app.person.clone());
    let ask = |cx: &mut TestAppContext| {
        person
            .update(cx, |person, cx| person.ask_at_times("проверить", cx))
            .detach();
        cx.run_until_parked();
        script.count()
    };
    assert_eq!(ask(cx), 1);
    script.answer(cx, Ok(()));
    assert_eq!(ask(cx), 1);
    for (on, asked) in [(false, 2), (true, 3)] {
        opened
            .app
            .update(cx, |app, cx| app.switch_confirming(on, cx));
        assert_eq!(script.count(), asked);
        script.answer(cx, Ok(()));
    }
    assert_eq!(ask(cx), 4);
}

#[gpui_kit::test]
fn the_production_mark_comes_off_only_with_a_yes(cx: &mut TestAppContext) {
    let opened = open_with(cx, hosts(), |settings| settings.confirm_person = true);
    let script = Script::of(&opened, cx);
    cx.simulate_window_resize(opened.window.into(), size(px(1180.), px(900.)));
    cx.run_until_parked();
    let pick = |cx: &mut TestAppContext, at: usize| {
        opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window.within("environment").click(at, cx);
        });
        cx.run_until_parked();
    };
    let mark = |cx: &mut TestAppContext, id: &str| {
        opened.read(cx, |app| {
            app.store.as_ref().unwrap().host(id).unwrap().environment
        })
    };
    opened.in_window(cx, |window, cx| window.click("host-shop", cx));
    pick(cx, 0);
    assert_eq!(script.last(), "снять отметку «Боевой» с хоста «Магазин»");
    pick(cx, 1);
    assert_eq!(script.count(), 1);
    assert_eq!(mark(cx, "shop"), Environment::Production);
    script.answer(cx, Err(Refusal::Cancelled));
    assert_eq!(mark(cx, "shop"), Environment::Production);
    assert!(problem(&opened, cx).starts_with("Хост «Магазин» остался боевым"));

    // The yes is for that host as it was, whichever is selected now.
    pick(cx, 1);
    change(&opened, cx, "shop", |host| {
        host.address = "new.example".into()
    });
    script.answer(cx, Ok(()));
    assert_eq!(mark(cx, "shop"), Environment::Production);
    pick(cx, 1);
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("host-pi", cx);
    });
    script.answer(cx, Ok(()));
    assert_eq!(mark(cx, "shop"), Environment::Test);
    assert_eq!(mark(cx, "pi"), Environment::Normal);

    // Making a host a production one is free, and so is the rest of its card.
    let asked = script.count();
    pick(cx, 2);
    assert_eq!(mark(cx, "pi"), Environment::Production);
    opened.replace_text(cx, "host-name", "Малина");
    assert_eq!(script.count(), asked);
}

#[gpui_kit::test]
fn nothing_is_asked_while_it_is_off(cx: &mut TestAppContext) {
    let opened = open(cx, hosts());
    let script = Script::of(&opened, cx);
    assert!(!opened.read(cx, |app| app.is_guarded("shop")));
    opened.app.update(cx, |app, cx| {
        app.selected = Some("shop".into());
        cx.notify();
    });
    cx.simulate_window_resize(opened.window.into(), size(px(1180.), px(900.)));
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.within("environment").click(0usize, cx);
    });
    let host = opened.read(cx, |app| app.selected_host().cloned()).unwrap();
    assert_eq!(host.environment, Environment::Normal);
    assert_eq!(script.count(), 0);
}

// ---- into a container ----

/// The log of `shop-web` on a production host that is guarded.
fn shop(cx: &mut TestAppContext) -> (TestServer, Opened, Rc<Script>) {
    let server = docker_server();
    let host = production(server_host(&box_id(), "Касса", &server));
    let opened = open_with(cx, vec![host], |settings| settings.confirm_person = true);
    let script = Script::of(&opened, cx);
    connect(&opened, cx, &box_id());
    log_in(&opened, cx, 0);
    click(&opened, cx, "pane-docker");
    open_log(&opened, cx, "shop-web");
    wait_shown(&opened, cx, "container-terminal");
    (server, opened, script)
}

/// Every shell in a container the server was asked for.
fn entered(server: &TestServer) -> usize {
    let docker = server.state.docker.lock().unwrap();
    let execs = docker.commands.iter();
    execs.filter(|c| c.contains("docker exec")).count()
}

/// Time for whatever was wrongly sent to arrive.
fn settle(cx: &mut TestAppContext) {
    for _ in 0..80 {
        cx.executor().advance_clock(Duration::from_millis(20));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// "Войти" in the question of Boxfish, which shows the exact command.
fn agree(opened: &Opened, cx: &mut TestAppContext, server: &TestServer) {
    wait(opened, cx, "the question", dialog_open);
    let shown = label(opened, cx, "container-confirm-command").unwrap();
    assert!(shown.contains(&id_of(server, "shop-web")), "{shown}");
    click(opened, cx, "container-confirm");
    wait(opened, cx, "the question to close", |opened, cx| {
        !dialog_open(opened, cx)
    });
}

fn forget(opened: &Opened, cx: &mut TestAppContext) {
    let person = opened.read(cx, |app| app.person.clone());
    person.update(cx, |person, _| person.forget());
}

fn count_tabs(opened: &Opened, cx: &mut TestAppContext) -> usize {
    opened.read(cx, |app| app.tabs.len())
}

fn close_tab(opened: &Opened, cx: &mut TestAppContext, at: usize) {
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            let tab = app.tabs[at].clone();
            app.remove_tab(&tab, window, cx);
        })
    });
    cx.run_until_parked();
}

fn delete(opened: &Opened, cx: &mut TestAppContext) {
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.delete_host(&box_id(), window, cx))
    });
    cx.run_until_parked();
}

/// In through a yes, then out again: tab 1 offers "Войти снова".
fn entered_and_left(cx: &mut TestAppContext) -> (TestServer, Opened, Rc<Script>) {
    let (server, opened, script) = shop(cx);
    click(&opened, cx, "container-terminal");
    agree(&opened, cx, &server);
    script.answer(cx, Ok(()));
    wait(&opened, cx, "the shell", |opened, cx| {
        count_tabs(opened, cx) == 2 && see(opened, cx, 1, |tab| tab.is_live())
    });
    assert_eq!((script.count(), entered(&server)), (1, 1));
    type_line(&opened, cx, "exit 0");
    wait_shown(&opened, cx, "enter-again");
    forget(&opened, cx);
    (server, opened, script)
}

fn alone_after_exit(cx: &mut TestAppContext) -> (TestServer, Opened, Rc<Script>) {
    let (server, opened, script) = entered_and_left(cx);
    close_tab(&opened, cx, 0);
    assert_eq!(count_tabs(&opened, cx), 1);
    wait(
        &opened,
        cx,
        "the last host connection to close",
        |opened, cx| {
            let host = see(opened, cx, 0, |tab| tab.host.clone());
            boxfish_core::ssh::active_for(&host).is_none()
        },
    );
    (server, opened, script)
}

#[gpui_kit::test]
fn entering_again_without_other_tabs_asks_for_the_server_password_once(cx: &mut TestAppContext) {
    let (server, opened, script) = alone_after_exit(cx);
    click(&opened, cx, "enter-again");
    wait_for_password_question(&opened, cx, 0);
    opened.in_window(cx, |window, cx| {
        window.input("correct horse", cx);
        window.press("enter", cx);
    });
    agree(&opened, cx, &server);
    script.answer(cx, Ok(()));
    wait(
        &opened,
        cx,
        "the shell without a second password question",
        |opened, cx| {
            assert!(
                !see(opened, cx, 0, |tab| matches!(
                    tab.ask,
                    Some(crate::session::Ask::Secret(_))
                )),
                "the server password was requested a second time"
            );
            see(opened, cx, 0, |tab| tab.is_live())
        },
    );
    assert_eq!((script.count(), entered(&server)), (2, 2));

    // A new connection must not reuse the owner's yes for the lost one.
    server.state.kill_connections();
    wait(&opened, cx, "the live connection to break", |opened, cx| {
        !see(opened, cx, 0, |tab| tab.is_live())
    });
    click(&opened, cx, "enter-again");
    wait_for_password_question(&opened, cx, 0);
    opened.in_window(cx, |window, cx| {
        window.input("correct horse", cx);
        window.press("enter", cx);
    });
    agree(&opened, cx, &server);
    assert_eq!(
        script.count(),
        3,
        "a new connection needs a new owner confirmation"
    );
    assert_eq!(entered(&server), 2);
    script.answer(cx, Ok(()));
    wait(&opened, cx, "the shell after the cut", |opened, cx| {
        see(opened, cx, 0, |tab| tab.is_live())
    });
    assert_eq!(entered(&server), 3);
}

#[gpui_kit::test]
fn entering_again_alone_still_rejects_wrong_passwords_and_owner_refusals(cx: &mut TestAppContext) {
    let (server, opened, script) = alone_after_exit(cx);
    click(&opened, cx, "enter-again");
    wait_for_password_question(&opened, cx, 0);
    opened.in_window(cx, |window, cx| {
        window.input("wrong password", cx);
        window.press("enter", cx);
    });
    wait_for_password_question(&opened, cx, 0);
    assert_eq!(entered(&server), 1);
    opened.in_window(cx, |window, cx| {
        window.input("correct horse", cx);
        window.press("enter", cx);
    });
    for (at, refusal) in [Refusal::Cancelled, Refusal::Failed, Refusal::Unavailable]
        .into_iter()
        .enumerate()
    {
        agree(&opened, cx, &server);
        assert_eq!(script.count(), at + 2);
        script.answer(cx, Err(refusal));
        settle(cx);
        assert_eq!(entered(&server), 1);
        assert!(!see(&opened, cx, 0, |tab| tab.is_live()));
        assert!(problem(&opened, cx).contains(refusal.text()));
        wait_no_connection(&opened, cx);
        click(&opened, cx, "enter-again");
        wait_for_password_question(&opened, cx, 0);
        opened.in_window(cx, |window, cx| {
            window.input("correct horse", cx);
            window.press("enter", cx);
        });
    }
    agree(&opened, cx, &server);
    script.answer(cx, Ok(()));
    wait(&opened, cx, "the approved shell", |opened, cx| {
        see(opened, cx, 0, |tab| tab.is_live())
    });
    assert_eq!((script.count(), entered(&server)), (5, 2));
}

fn wait_no_connection(opened: &Opened, cx: &mut TestAppContext) {
    wait(
        opened,
        cx,
        "the cancelled connection to close",
        |opened, cx| {
            // Closed dialogs must finish their exit transition and release callbacks.
            opened.in_window(cx, |window, cx| window.render_frame(cx));
            let host = see(opened, cx, 0, |tab| tab.host.clone());
            boxfish_core::ssh::active_for(&host).is_none()
        },
    );
}

#[gpui_kit::test]
fn cancelling_reentry_releases_the_only_connection(cx: &mut TestAppContext) {
    use gpui_kit::component::WindowExt as _;
    let (server, opened, script) = alone_after_exit(cx);
    for how in 0..3 {
        click(&opened, cx, "enter-again");
        wait_for_password_question(&opened, cx, 0);
        opened.in_window(cx, |window, cx| {
            window.input("correct horse", cx);
            window.press("enter", cx);
        });
        wait(&opened, cx, "the reentry question", dialog_open);
        match how {
            0 => click(&opened, cx, "cancel"),
            1 => press(&opened, cx, "escape"),
            _ => opened.in_window(cx, |window, cx| window.close_dialog(cx)),
        }
        settle(cx);
        assert!(!dialog_open(&opened, cx));
        assert_eq!((script.count(), entered(&server)), (1, 1));
        wait_no_connection(&opened, cx);
    }
}

fn late_owner_answer_keeps_the_new_question(cx: &mut TestAppContext, answer: Result<(), Refusal>) {
    let (server, opened, script) = alone_after_exit(cx);
    click(&opened, cx, "enter-again");
    wait_for_password_question(&opened, cx, 0);
    opened.in_window(cx, |window, cx| {
        window.input("correct horse", cx);
        window.press("enter", cx);
    });
    agree(&opened, cx, &server);
    assert_eq!(script.count(), 2);
    click(&opened, cx, "enter-again");
    wait(&opened, cx, "the newer question", dialog_open);
    let newer = see(&opened, cx, 0, |tab| {
        tab.inside.as_ref().unwrap().pending.clone().unwrap()
    });
    script.answer(cx, answer);
    settle(cx);
    assert_eq!(entered(&server), 1);
    assert!(!see(&opened, cx, 0, |tab| tab.is_live()));
    assert!(see(&opened, cx, 0, |tab| tab
        .inside
        .as_ref()
        .unwrap()
        .pending
        .as_ref()
        .unwrap()
        .ptr_eq(&newer)));
    let host = see(&opened, cx, 0, |tab| tab.host.clone());
    assert!(boxfish_core::ssh::active_for(&host).is_some());
    click(&opened, cx, "cancel");
    wait_no_connection(&opened, cx);
}

#[gpui_kit::test]
fn a_late_owner_refusal_does_not_release_the_new_question(cx: &mut TestAppContext) {
    late_owner_answer_keeps_the_new_question(cx, Err(Refusal::Failed));
}

#[gpui_kit::test]
fn a_late_owner_yes_does_not_enter_or_release_the_new_question(cx: &mut TestAppContext) {
    late_owner_answer_keeps_the_new_question(cx, Ok(()));
}

#[gpui_kit::test]
fn closing_the_window_releases_the_reentry_question(cx: &mut TestAppContext) {
    let (server, opened, script) = alone_after_exit(cx);
    click(&opened, cx, "enter-again");
    wait_for_password_question(&opened, cx, 0);
    opened.in_window(cx, |window, cx| {
        window.input("correct horse", cx);
        window.press("enter", cx);
    });
    wait(
        &opened,
        cx,
        "the question before closing the window",
        dialog_open,
    );
    let host = see(&opened, cx, 0, |tab| tab.host.clone());
    opened.in_window(cx, |window, _| window.remove_window());
    settle(cx);
    assert!(boxfish_core::ssh::active_for(&host).is_none());
    assert_eq!((script.count(), entered(&server)), (1, 1));
}

#[gpui_kit::test]
fn a_moved_host_releases_the_approved_reentry_connection(cx: &mut TestAppContext) {
    let (server, opened, script) = alone_after_exit(cx);
    click(&opened, cx, "enter-again");
    wait_for_password_question(&opened, cx, 0);
    opened.in_window(cx, |window, cx| {
        window.input("correct horse", cx);
        window.press("enter", cx);
    });
    wait(
        &opened,
        cx,
        "the question before moving the host",
        dialog_open,
    );
    let original = see(&opened, cx, 0, |tab| tab.host.clone());
    opened.app.update(cx, |app, _| {
        app.store.as_mut().unwrap().settings.confirm_person = false;
    });
    change(&opened, cx, &box_id(), |host| host.port += 1);
    agree(&opened, cx, &server);
    wait(
        &opened,
        cx,
        "the moved connection to close",
        |opened, cx| {
            opened.in_window(cx, |window, cx| window.render_frame(cx));
            boxfish_core::ssh::active_for(&original).is_none()
        },
    );
    assert_eq!((script.count(), entered(&server)), (1, 1));
    assert!(!see(&opened, cx, 0, |tab| tab.is_live()));
}

#[gpui_kit::test]
fn entering_again_alone_reconfirms_after_a_cut_during_the_owner_question(cx: &mut TestAppContext) {
    let (server, opened, script) = alone_after_exit(cx);
    click(&opened, cx, "enter-again");
    wait_for_password_question(&opened, cx, 0);
    opened.in_window(cx, |window, cx| {
        window.input("correct horse", cx);
        window.press("enter", cx);
    });
    agree(&opened, cx, &server);
    assert_eq!(script.count(), 2);
    server.state.kill_connections();
    wait(&opened, cx, "the connection to break", |opened, cx| {
        let host = see(opened, cx, 0, |tab| tab.host.clone());
        boxfish_core::ssh::active_for(&host).is_none()
    });
    script.answer(cx, Ok(()));
    wait_for_password_question(&opened, cx, 0);
    assert_eq!(entered(&server), 1);
    opened.in_window(cx, |window, cx| {
        window.input("correct horse", cx);
        window.press("enter", cx);
    });
    agree(&opened, cx, &server);
    assert_eq!(
        script.count(),
        3,
        "a cut must require a new owner confirmation"
    );
    assert_eq!(entered(&server), 1);
    script.answer(cx, Ok(()));
    wait(&opened, cx, "the newly approved shell", |opened, cx| {
        see(opened, cx, 0, |tab| tab.is_live())
    });
    assert_eq!(entered(&server), 2);
}

/// One way to a container: no command without a yes, one with it.
fn way_in(cx: &mut TestAppContext, press_it: impl Fn(&Opened, &mut TestAppContext)) -> bool {
    let (server, opened, script) = shop(cx);
    for (at, refusal) in [Refusal::Cancelled, Refusal::Failed, Refusal::Interrupted]
        .into_iter()
        .enumerate()
    {
        press_it(&opened, cx);
        assert_eq!(script.count(), at);
        agree(&opened, cx, &server);
        assert_eq!(script.count(), at + 1);
        assert_eq!(script.last(), "войти в контейнер на боевом сервере «Касса»");
        // Nothing moves while the question is on the screen.
        settle(cx);
        assert_eq!((count_tabs(&opened, cx), entered(&server)), (1, 0));
        script.answer(cx, Err(refusal));
        settle(cx);
        assert_eq!((count_tabs(&opened, cx), entered(&server)), (1, 0));
        assert_eq!(
            problem(&opened, cx),
            format!(
                "Вход в контейнер не выполнен на «Касса»: {}.",
                refusal.text()
            )
        );
    }
    press_it(&opened, cx);
    agree(&opened, cx, &server);
    script.answer(cx, Ok(()));
    wait(&opened, cx, "the shell", |opened, cx| {
        count_tabs(opened, cx) == 2 && see(opened, cx, 1, |tab| tab.is_live())
    });
    settle(cx);
    assert_eq!((script.count(), entered(&server)), (4, 1));
    opened.read(cx, |app| app.grid_of(app.tabs[0].entity_id()).is_some())
}

/// The arrow beside "Терминал" and its item number `at`.
fn from_menu(at: usize) -> impl Fn(&Opened, &mut TestAppContext) {
    move |opened, cx| {
        click(opened, cx, "popup");
        for _ in 0..at {
            press(opened, cx, "down");
        }
        press(opened, cx, "enter");
    }
}

#[gpui_kit::test]
fn a_container_opens_in_a_tab_only_with_a_yes(cx: &mut TestAppContext) {
    let beside = way_in(cx, |opened, cx| click(opened, cx, "container-terminal"));
    assert!(!beside);
}

#[gpui_kit::test]
fn a_container_opens_on_the_right_only_with_a_yes(cx: &mut TestAppContext) {
    assert!(way_in(cx, from_menu(2)));
}

#[gpui_kit::test]
fn a_container_opens_below_only_with_a_yes(cx: &mut TestAppContext) {
    assert!(way_in(cx, from_menu(3)));
}

#[gpui_kit::test]
fn a_container_is_picked_for_a_split_only_with_a_yes(cx: &mut TestAppContext) {
    assert!(way_in(cx, |opened, cx| {
        click(opened, cx, "split-right");
        wait_shown(opened, cx, "pick-container-shop-web");
        click(opened, cx, "pick-container-shop-web");
    }));
}

#[gpui_kit::test]
fn a_container_is_entered_again_only_with_a_yes(cx: &mut TestAppContext) {
    let (server, opened, script) = entered_and_left(cx);
    for (at, refusal) in [Refusal::Cancelled, Refusal::Failed]
        .into_iter()
        .enumerate()
    {
        click(&opened, cx, "enter-again");
        agree(&opened, cx, &server);
        assert_eq!(script.count(), at + 2);
        script.answer(cx, Err(refusal));
        settle(cx);
        assert_eq!(entered(&server), 1);
        assert!(!see(&opened, cx, 1, |tab| tab.is_live()));
        assert!(problem(&opened, cx).contains(refusal.text()));
        assert!(shown(&opened, cx, "enter-again"));
    }
    click(&opened, cx, "enter-again");
    agree(&opened, cx, &server);
    script.answer(cx, Ok(()));
    wait(&opened, cx, "the second shell", |opened, cx| {
        see(opened, cx, 1, |tab| tab.is_live())
    });
    settle(cx);
    assert_eq!((script.count(), entered(&server)), (4, 2));
}

#[gpui_kit::test]
fn a_lost_connection_leads_into_no_container(cx: &mut TestAppContext) {
    let (server, opened, script) = shop(cx);
    click(&opened, cx, "container-terminal");
    agree(&opened, cx, &server);
    script.answer(cx, Ok(()));
    wait(&opened, cx, "the shell", |opened, cx| {
        count_tabs(opened, cx) == 2 && see(opened, cx, 1, |tab| tab.is_live())
    });
    server.state.kill_connections();
    wait(&opened, cx, "the loss", |opened, cx| {
        (0..2).all(|at| see(opened, cx, at, |tab| !tab.is_live()))
    });
    // The terminal of the host comes back by itself, the container does not.
    assert!(see(&opened, cx, 0, |tab| tab.is_retrying()));
    assert!(!see(&opened, cx, 1, |tab| tab.is_retrying()));
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.show_tab(Some(0), window, cx))
    });
    cx.executor().advance_clock(Duration::from_secs(5));
    type_password(&opened, cx, 0);
    settle(cx);
    cx.executor().advance_clock(Duration::from_secs(120));
    settle(cx);
    assert!(!see(&opened, cx, 1, |tab| tab.is_live()));
    assert_eq!((script.count(), entered(&server)), (1, 1));
}

#[gpui_kit::test]
fn a_late_yes_opens_no_container(cx: &mut TestAppContext) {
    let (server, opened, script) = shop(cx);
    let ask = |cx: &mut TestAppContext| {
        forget(&opened, cx);
        click(&opened, cx, "container-terminal");
        agree(&opened, cx, &server);
    };
    let late = |cx: &mut TestAppContext, why: &str| {
        script.answer(cx, Ok(()));
        settle(cx);
        assert_eq!((count_tabs(&opened, cx), entered(&server)), (1, 0), "{why}");
        assert!(problem(&opened, cx).contains(why), "{why}");
    };
    // Another address.
    ask(cx);
    change(&opened, cx, &box_id(), |host| host.port += 1);
    late(cx, "хост за это время изменился");
    change(&opened, cx, &box_id(), |host| host.port -= 1);

    // Another mark.
    ask(cx);
    change(&opened, cx, &box_id(), |host| {
        host.set_environment(Environment::Test)
    });
    late(cx, "хост за это время изменился");
    change(&opened, cx, &box_id(), |host| {
        host.set_environment(Environment::Production)
    });

    // Another shell.
    ask(cx);
    server.state.kill_connections();
    wait(&opened, cx, "the loss", |opened, cx| {
        see(opened, cx, 0, |tab| !tab.is_live())
    });
    cx.executor().advance_clock(Duration::from_secs(5));
    type_password(&opened, cx, 0);
    late(cx, "терминал за это время переподключился");

    // No host any more.
    wait_shown(&opened, cx, "container-terminal");
    ask(cx);
    delete(&opened, cx);
    late(cx, "хост за это время изменился");
}

#[gpui_kit::test]
fn a_late_yes_enters_nothing_again(cx: &mut TestAppContext) {
    let (server, opened, script) = entered_and_left(cx);
    let ask = |cx: &mut TestAppContext| {
        forget(&opened, cx);
        click(&opened, cx, "enter-again");
        agree(&opened, cx, &server);
    };
    let late = |cx: &mut TestAppContext| {
        script.answer(cx, Ok(()));
        settle(cx);
        assert_eq!(entered(&server), 1);
        assert!(problem(&opened, cx).contains("хост за это время изменился"));
    };
    ask(cx);
    change(&opened, cx, &box_id(), |host| host.port += 1);
    late(cx);
    change(&opened, cx, &box_id(), |host| host.port -= 1);
    ask(cx);
    change(&opened, cx, &box_id(), |host| {
        host.set_environment(Environment::Test)
    });
    late(cx);
    change(&opened, cx, &box_id(), |host| {
        host.set_environment(Environment::Production)
    });
    ask(cx);
    delete(&opened, cx);
    late(cx);
}

/// The tab the question was about is closed under it.
#[gpui_kit::test]
fn a_yes_for_a_closed_tab_enters_nothing(cx: &mut TestAppContext) {
    let (server, opened, script) = shop(cx);
    click(&opened, cx, "container-terminal");
    agree(&opened, cx, &server);
    close_tab(&opened, cx, 0);
    script.answer(cx, Ok(()));
    settle(cx);
    assert_eq!((count_tabs(&opened, cx), entered(&server)), (0, 0));
}

#[gpui_kit::test]
fn a_yes_for_a_closed_container_enters_nothing(cx: &mut TestAppContext) {
    let (server, opened, script) = entered_and_left(cx);
    click(&opened, cx, "enter-again");
    agree(&opened, cx, &server);
    close_tab(&opened, cx, 1);
    script.answer(cx, Ok(()));
    settle(cx);
    assert_eq!((count_tabs(&opened, cx), entered(&server)), (1, 1));
}

/// Deleting a host from the list leaves its tabs open and on the server.
#[gpui_kit::test]
fn a_deleted_production_host_is_still_guarded(cx: &mut TestAppContext) {
    let (server, opened, script) = entered_and_left(cx);
    delete(&opened, cx);
    click(&opened, cx, "enter-again");
    agree(&opened, cx, &server);
    settle(cx);
    assert_eq!((script.count(), entered(&server)), (2, 1), "asked, entered");
    script.answer(cx, Err(Refusal::Cancelled));
    settle(cx);
    assert_eq!(entered(&server), 1);
}

#[gpui_kit::test]
fn containers_of_a_deleted_production_host_are_still_guarded(cx: &mut TestAppContext) {
    let (server, opened, script) = shop(cx);
    delete(&opened, cx);
    click(&opened, cx, "docker-stop");
    click(&opened, cx, "docker-confirm");
    settle(cx);
    assert_eq!(
        (script.count(), done(&server).len()),
        (1, 0),
        "asked, stopped"
    );
}

/// The way back in fails after the yes; the button on the failure is pressed
/// long after.
#[gpui_kit::test]
fn a_failed_entry_does_not_keep_its_yes(cx: &mut TestAppContext) {
    let (server, opened, script) = entered_and_left(cx);
    click(&opened, cx, "enter-again");
    agree(&opened, cx, &server);
    close_tab(&opened, cx, 0);
    server.state.away.store(true, SeqCst);
    server.state.kill_connections();
    script.answer(cx, Ok(()));
    wait(&opened, cx, "the failure", |opened, cx| {
        shown(opened, cx, "connect-again")
    });
    assert_eq!((script.count(), entered(&server)), (2, 1));

    cx.executor().advance_clock(FRESH * 12);
    server.state.away.store(false, SeqCst);
    click(&opened, cx, "connect-again");
    wait_for_password_question(&opened, cx, 0);
    opened.in_window(cx, |window, cx| {
        window.input("correct horse", cx);
        window.press("enter", cx);
    });
    settle(cx);
    assert_eq!(entered(&server), 1, "entered an hour after the yes");
    assert!(dialog_open(&opened, cx));
}

#[gpui_kit::test]
fn one_yes_is_shared_until_a_no_or_a_break(cx: &mut TestAppContext) {
    let (server, opened, script) = shop(cx);
    let person = opened.read(cx, |app| app.person.clone());
    // A yes to a container action lets into a container as well.
    click(&opened, cx, "docker-restart");
    click(&opened, cx, "docker-confirm");
    script.answer(cx, Ok(()));
    wait(&opened, cx, "the restart", |_, _| done(&server).len() == 1);
    // The buttons are off while the restart is under way.
    wait(&opened, cx, "the end of the restart", |opened, cx| {
        opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            let button = window.try_find("container-terminal");
            button.is_some_and(|button| button.disabled() != Some(true))
        })
    });
    click(&opened, cx, "container-terminal");
    agree(&opened, cx, &server);
    wait(&opened, cx, "the shell", |_, _| entered(&server) == 1);
    assert_eq!(script.count(), 1);
    wait(&opened, cx, "the tab", |opened, cx| {
        see(opened, cx, 1, |tab| tab.is_live())
    });
    // And to a snippet.
    let host = box_id();
    let run_it = |cx: &mut TestAppContext| {
        let app = opened.app.clone();
        opened.in_window(cx, |window, cx| {
            app.update(cx, |app, cx| {
                let tab = app.tabs[0].clone();
                app.run_confirmed(&tab, &host, "uptime", window, cx);
            })
        });
        cx.run_until_parked();
    };
    run_it(cx);
    assert_eq!(script.count(), 1);
    assert!(ran(&opened, cx, &server));

    // Leaving the window ends it, and so does a no.
    person.update(cx, |person, _| person.left());
    type_line(&opened, cx, "exit 0");
    wait_shown(&opened, cx, "enter-again");
    click(&opened, cx, "enter-again");
    agree(&opened, cx, &server);
    assert_eq!(script.count(), 2);
    script.answer(cx, Err(Refusal::Cancelled));
    run_it(cx);
    assert_eq!(script.count(), 3);
    script.answer(cx, Ok(()));
    assert!(ran(&opened, cx, &server));
    assert_eq!(entered(&server), 1);
}

// ---- snippets with variables ----

/// Ends the line on the terminal and tells what was on it.
fn on_the_line(opened: &Opened, cx: &mut TestAppContext, server: &TestServer, at: usize) -> String {
    let before = lines(server).len();
    let terminal = see(opened, cx, at, |tab| tab.terminal.clone());
    terminal.update(cx, |terminal, cx| terminal.input(b"\n".to_vec(), cx));
    wait(opened, cx, "the line", |_, _| lines(server).len() > before);
    lines(server).last().unwrap().trim_end().to_string()
}

fn run_filled(opened: &Opened, cx: &mut TestAppContext, value: &str, whole: &str) {
    click(opened, cx, "snippet-run:up");
    assert!(shown(opened, cx, "snippet-fill"));
    assert!(!dialog_open(opened, cx));
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.press("cmd-a", cx);
        window.input(value, cx);
    });
    press(opened, cx, "enter");
    assert!(dialog_open(opened, cx));
    assert_eq!(
        label(opened, cx, "snippet-confirm-command").as_deref(),
        Some(whole)
    );
    click(opened, cx, "snippet-run");
    wait(opened, cx, "the question to close", |opened, cx| {
        !dialog_open(opened, cx)
    });
}

#[gpui_kit::test]
fn a_filled_snippet_runs_as_it_was_confirmed(cx: &mut TestAppContext) {
    let (server, opened, script) = at_work(cx);
    change(&opened, cx, &box_id(), |host| {
        host.snippets[0].command = "tail -n {{строк:50}} {{файл}}".into()
    });
    let refusals = [
        Refusal::Cancelled,
        Refusal::Failed,
        Refusal::NoPassword,
        Refusal::Interrupted,
        Refusal::Unavailable,
    ];
    for (at, refusal) in refusals.into_iter().enumerate() {
        run_filled(&opened, cx, "app.log", "tail -n 50 app.log");
        assert_eq!(script.count(), at + 1);
        assert_eq!(on_the_line(&opened, cx, &server, 0), "");
        script.answer(cx, Err(refusal));
        settle(cx);
        assert_eq!(on_the_line(&opened, cx, &server, 0), "");
        assert!(problem(&opened, cx).contains(refusal.text()));
    }
    let sent = |server: &TestServer| lines(server).iter().any(|line| line.contains("tail"));
    assert!(!sent(&server));

    // The snippet and the fields change under the question: what was shown runs.
    run_filled(&opened, cx, "app.log", "tail -n 50 app.log");
    change(&opened, cx, &box_id(), |host| {
        host.snippets[0].command = "rm {{файл}}".into()
    });
    script.answer(cx, Ok(()));
    assert_eq!(on_the_line(&opened, cx, &server, 0), "tail -n 50 app.log");
    assert_eq!(on_the_line(&opened, cx, &server, 0), "");

    // Within five minutes another value is shown by Boxfish, not by macOS.
    let asked = script.count();
    run_filled(&opened, cx, "other.log", "rm other.log");
    assert_eq!(script.count(), asked);
    assert_eq!(on_the_line(&opened, cx, &server, 0), "rm other.log");
}

/// A shared snippet runs only on the host whose panel it was started in.
#[gpui_kit::test]
fn a_shared_snippet_goes_to_one_host(cx: &mut TestAppContext) {
    let servers = [files_server(), files_server()];
    let ids = [box_id(), format!("{}-2", box_id())];
    let hosts = [("Касса", 0), ("Витрина", 1)]
        .map(|(name, at)| production(server_host(&ids[at], name, &servers[at])));
    let opened = open_with(cx, hosts.into(), |settings| settings.confirm_person = true);
    let script = Script::of(&opened, cx);
    let app = opened.app.clone();
    opened.in_window(cx, |_, cx| {
        app.update(cx, |app, cx| {
            app.store.as_mut().unwrap().shared_snippets = vec![Snippet {
                id: "up".into(),
                name: "Хвост".into(),
                command: "tail {{файл}}".into(),
            }];
            app.hosts_edited(cx);
        })
    });
    for (at, id) in ids.iter().enumerate() {
        connect(&opened, cx, id);
        log_in(&opened, cx, at);
    }
    click(&opened, cx, "pane-snippets");
    run_filled(&opened, cx, "a.log", "tail a.log");
    assert_eq!(
        script.last(),
        "выполнить сниппет на боевом сервере «Витрина»"
    );
    script.answer(cx, Err(Refusal::Cancelled));
    settle(cx);
    assert_eq!(on_the_line(&opened, cx, &servers[1], 1), "");
    run_filled(&opened, cx, "a.log", "tail a.log");
    script.answer(cx, Ok(()));
    assert_eq!(on_the_line(&opened, cx, &servers[1], 1), "tail a.log");
    assert_eq!(on_the_line(&opened, cx, &servers[0], 0), "");

    // The yes of one host is good for the other: it is about the person.
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.show_tab(Some(0), window, cx))
    });
    click(&opened, cx, "pane-snippets");
    run_filled(&opened, cx, "b.log", "tail b.log");
    assert_eq!(script.count(), 2);
    assert_eq!(on_the_line(&opened, cx, &servers[0], 0), "tail b.log");
}
