//! Notifications of the system about what an agent did without a question.

use super::*;
use crate::ActionNotices;
use gpui_kit::SystemNotification;
use std::path::Path;

const GOOD: &str = "cat /etc/os-release";
/// Longer than one notification gathers.
const TURN: Duration = Duration::from_secs(11);

fn here() -> &'static Path {
    Path::new("/data/here")
}

fn told(cx: &mut TestAppContext) -> Vec<(String, String)> {
    let out = cx.delivered_system_notifications().into_iter();
    out.map(|it| (it.title.to_string(), it.body.to_string()))
        .collect()
}

fn pair(title: &str, body: &str) -> (String, String) {
    (title.into(), body.into())
}

fn turn(cx: &mut TestAppContext) {
    cx.executor().advance_clock(TURN);
    cx.run_until_parked();
}

struct Desk {
    stage: Stage,
    notices: Entity<ActionNotices>,
}

impl Desk {
    /// `open` allows everything, `shop` asks and `live` is a production host.
    fn new(cx: &mut TestAppContext) -> Self {
        let stage = open(cx, ready());
        cx.update(|cx| cx.set_app_identity("Boxfish.Test", "Boxfish"));
        stage.server.state.docker.lock().unwrap().demo();
        let mut live = stage.host("live", "Касса", AgentAccess::Ask);
        live.set_environment(Environment::Production);
        let hosts = vec![
            stage.host("open", "Стенд", AgentAccess::Allow),
            stage.host("shop", "Магазин", AgentAccess::Ask),
            live,
        ];
        stage.set_hosts(cx, hosts);
        // The person looks at the window: these come all the same.
        stage.in_window(cx, |window, _| window.activate_window());
        cx.run_until_parked();
        let (agents, card) = (stage.agents.clone(), stage.card.clone());
        let notices = cx.new(|cx| ActionNotices::new(&agents, card, here(), true, cx));
        Self { stage, notices }
    }

    /// Runs a call to its line in the journal of the window.
    fn call(&self, cx: &mut TestAppContext, agent: &Agent, tool: &'static str, arguments: Value) {
        let lines = |cx: &mut TestAppContext| {
            let agents = &self.stage.agents;
            agents.read_with(cx, |agents, _| agents.journal().count())
        };
        let before = lines(cx);
        let call = self.stage.start(agent, tool, arguments);
        self.stage.reply(cx, call);
        self.stage.wait(cx, "the line", |cx| lines(cx) > before);
    }

    fn run(&self, cx: &mut TestAppContext, agent: &Agent, host: &str, command: &str) {
        self.call(cx, agent, "run_command", run(host, command, "причина"));
    }

    fn subject_of(&self, cx: &mut TestAppContext, at: usize) -> String {
        let tag = cx.delivered_system_notifications()[at].tag.clone();
        assert!(ActionNotices::owns(&tag));
        let line = self
            .notices
            .update(cx, |notices, _| notices.opened(&tag))
            .unwrap();
        line.subject
    }
}

#[gpui_kit::test]
fn each_way_past_the_question_is_told_and_an_answer_is_not(cx: &mut TestAppContext) {
    let desk = Desk::new(cx);
    let stage = &desk.stage;
    let agent = stage.agent("Claude Code");

    // A host that allows everything.
    desk.run(cx, &agent, "open", GOOD);
    let host = pair("Команда без вопроса: успешно", "Стенд. Агент: Claude Code");
    assert_eq!(told(cx), std::slice::from_ref(&host));
    turn(cx);

    // Allowed on the card, once and for ever: the person knows.
    for button in ["request-allow", "request-always"] {
        let call = stage.start(&agent, "run_command", run("shop", GOOD, "причина"));
        stage.card_up(cx, button);
        stage.click(cx, button);
        stage.reply(cx, call).json();
    }
    turn(cx);
    assert_eq!(told(cx).len(), 1);
    // The rule made by it.
    desk.run(cx, &agent, "shop", GOOD);
    let rule = pair(
        "Команда без вопроса: успешно",
        "Магазин. Агент: Claude Code",
    );
    assert_eq!(told(cx), [host.clone(), rule.clone()]);
    turn(cx);

    // The request a temporary permission was given with, and what came after.
    let call = stage.start(&agent, "run_command", run("live", GOOD, "причина"));
    stage.wait(cx, "the request", |cx| stage.waiting(cx) == 1);
    let id = stage.broker.pending()[0].id;
    let hour = Duration::from_secs(60 * 60);
    stage.broker.approve_for(id, hour).unwrap();
    stage.reply(cx, call).json();
    turn(cx);
    assert_eq!(told(cx).len(), 2);
    let mut restart = about("live", "shop-api");
    restart["action"] = "restart".into();
    desk.call(cx, &agent, "docker_action", restart);
    let pass = pair(
        "Перезапуск контейнера без вопроса: успешно",
        "Касса. Агент: Claude Code",
    );
    assert_eq!(told(cx), [host, rule, pass]);
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn reading_is_not_told_about(cx: &mut TestAppContext) {
    let desk = Desk::new(cx);
    let agent = desk.stage.agent("Claude Code");
    let path = |path: &str| json!({"host": "open", "path": path, "reason": "причина"});
    let host = || json!({"host": "open", "reason": "причина"});
    for (tool, arguments) in [
        ("list_dir", path("/home/tester")),
        ("read_file", path("/no/such")),
        ("read_terminal", host()),
        ("server_info", host()),
        ("docker_list", host()),
        ("docker_logs", about("open", "shop-api")),
    ] {
        desk.call(cx, &agent, tool, arguments);
    }
    turn(cx);
    assert!(cx.shown_system_notifications().is_empty());
    desk.stage.hang_up(agent);
}

#[gpui_kit::test]
fn a_hostile_agent_gets_only_its_short_name_across(cx: &mut TestAppContext) {
    let desk = Desk::new(cx);
    let name = format!(
        "Свой\n\u{202e}агент\u{1b}[1m\u{200b}\r\t{}",
        "ы".repeat(300)
    );
    let agent = desk.stage.agent(&name);
    let write = json!({"host": "open", "path": "/no/such/s3cret-path", "content": "s3cret-text",
                       "reason": "s3cret-reason", "role": "s3cret-role"});
    desk.call(cx, &agent, "write_file", write);
    desk.run(cx, &agent, "open", "echo-both s3cret-command");
    turn(cx);
    let shown = cx.shown_system_notifications();
    assert_eq!(shown.len(), 2);
    assert_eq!(shown[0].title, "Запись файла без вопроса: ошибка");
    assert!(
        shown[0]
            .body
            .starts_with("Стенд. Агент: Свой агент [1m ыыы")
    );
    for SystemNotification { title, body, .. } in &shown {
        for text in [title, body] {
            assert!(!text.contains("s3cret") && !text.contains('⟦'), "{text}");
            assert!(!text.chars().any(char::is_control), "{text:?}");
            assert!(!text.contains(['\u{202e}', '\u{200b}']), "{text:?}");
            assert!(text.chars().count() < 100, "{text}");
        }
    }
    desk.stage.hang_up(agent);

    turn(cx);
    let nameless = desk.stage.agent("\u{200b}\n");
    desk.run(cx, &nameless, "open", GOOD);
    assert_eq!(told(cx)[1].1, "Стенд. Агент не назвал себя");
    desk.stage.hang_up(nameless);
}

#[gpui_kit::test]
fn a_run_of_actions_is_one_notification_that_keeps_its_error(cx: &mut TestAppContext) {
    let desk = Desk::new(cx);
    let agent = desk.stage.agent("Claude Code");
    desk.run(cx, &agent, "open", GOOD);
    let write = json!({"host": "open", "path": "/home/tester/a", "content": "", "reason": ""});
    desk.call(cx, &agent, "write_file", write);
    // Told at once about the first, and about the rest in one go.
    assert_eq!(cx.shown_system_notifications().len(), 1);
    turn(cx);
    let two = pair(
        "Действий без вопроса: 2",
        "Последнее: запись файла. Стенд. Агент: Claude Code",
    );
    assert_eq!(told(cx), [two]);

    desk.run(cx, &agent, "open", "echo-both");
    desk.run(cx, &agent, "open", GOOD);
    turn(cx);
    let failed = pair(
        "Действий без вопроса: 4, ошибок: 1",
        "Ошибка: команда. Стенд. Агент: Claude Code",
    );
    assert_eq!(told(cx), std::slice::from_ref(&failed));
    assert_eq!(cx.shown_system_notifications().len(), 3);

    // After a pause comes another one, and the error stays where it was.
    turn(cx);
    desk.run(cx, &agent, "open", GOOD);
    assert_eq!(told(cx).len(), 2);
    assert_eq!(told(cx)[0], failed);
    // A click leads to the error, or to the last action.
    assert_eq!(desk.subject_of(cx, 0), "echo-both");
    assert_eq!(desk.subject_of(cx, 1), GOOD);

    // What was seen is not counted again.
    desk.run(cx, &agent, "open", GOOD);
    assert_eq!(told(cx)[2].0, "Команда без вопроса: успешно");
    desk.stage.hang_up(agent);
}

#[gpui_kit::test]
fn a_click_does_not_lose_an_error_that_was_not_told_yet(cx: &mut TestAppContext) {
    let desk = Desk::new(cx);
    let agent = desk.stage.agent("Claude Code");
    desk.run(cx, &agent, "open", GOOD);
    desk.run(cx, &agent, "open", "echo-both");
    // What is on the screen is still about the first one alone.
    assert_eq!(told(cx)[0].0, "Команда без вопроса: успешно");
    assert_eq!(desk.subject_of(cx, 0), GOOD);
    turn(cx);
    assert_eq!(told(cx)[0].0, "Действий без вопроса: 2, ошибок: 1");
    assert_eq!(desk.subject_of(cx, 0), "echo-both");
    desk.stage.hang_up(agent);
}

#[gpui_kit::test]
fn a_waiting_request_keeps_its_notification(cx: &mut TestAppContext) {
    let desk = Desk::new(cx);
    let stage = &desk.stage;
    let agent = stage.agent("Claude Code");
    VisualTestContext::from_window(stage.window.into(), cx).deactivate_window();
    cx.run_until_parked();
    let call = stage.start(&agent, "run_command", run("shop", GOOD, ""));
    stage.wait(cx, "the request", |cx| stage.waiting(cx) == 1);
    let request = told(cx);
    assert_eq!(request[0].0, "Агент просит выполнить команду");

    // Not in the first seconds, when it is on the screen, and never instead.
    desk.run(cx, &agent, "open", GOOD);
    assert_eq!(told(cx), request);
    turn(cx);
    assert_eq!(told(cx).len(), 2);
    // Nor by their number: the system keeps only so many of one program.
    for _ in 0..15 {
        turn(cx);
        desk.run(cx, &agent, "open", GOOD);
    }
    let out = told(cx);
    assert_eq!(out.len(), 11);
    assert_eq!(out[0], request[0]);

    stage.broker.stop_all();
    stage.reply(cx, call).error();
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn switched_off_it_is_silent_and_takes_back_what_is_out(cx: &mut TestAppContext) {
    let desk = Desk::new(cx);
    let agent = desk.stage.agent("Claude Code");
    desk.run(cx, &agent, "open", GOOD);
    desk.run(cx, &agent, "open", GOOD);
    assert_eq!(told(cx).len(), 1);
    desk.notices.update(cx, |it, cx| it.switch(false, cx));
    turn(cx);
    desk.run(cx, &agent, "open", GOOD);
    turn(cx);
    assert!(told(cx).is_empty());
    assert_eq!(cx.shown_system_notifications().len(), 1);
    desk.notices.update(cx, |it, cx| it.switch(true, cx));
    desk.run(cx, &agent, "open", GOOD);
    assert_eq!(told(cx).len(), 1);
    desk.stage.hang_up(agent);
}

#[gpui_kit::test]
fn a_line_is_found_and_brought_into_view(cx: &mut TestAppContext) {
    let desk = Desk::new(cx);
    let stage = &desk.stage;
    let agent = stage.agent("Claude Code");
    desk.run(cx, &agent, "open", "echo-both");
    let oldest = stage
        .agents
        .read_with(cx, |agents, _| agents.journal().next().cloned())
        .unwrap();
    for _ in 0..40 {
        desk.run(cx, &agent, "open", GOOD);
    }
    // Something else is being looked for.
    stage.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("journal-search", cx);
        window.input("os-release", cx);
    });
    cx.run_until_parked();
    assert!(!stage.shows(cx, "journal-40"));
    let show = |cx: &mut TestAppContext| {
        stage.in_window(cx, |window, cx| {
            stage
                .page
                .update(cx, |page, cx| page.show_line(&oldest, window, cx))
        });
        for _ in 0..3 {
            stage.frame(cx);
        }
    };
    show(cx);
    assert!(stage.journal(cx, 40).contains("echo-both"));
    assert!(stage.shows(cx, "journal-reply"));
    let height = stage.in_window(cx, |window, _| window.viewport_size().height);
    let row = stage.bounds(cx, "journal-40");
    assert!(row.top() >= px(0.) && row.bottom() <= height, "{row:?}");
    // Asked for again, it stays open.
    show(cx);
    assert!(stage.shows(cx, "journal-reply"));
    stage.hang_up(agent);
}

#[gpui_kit::test]
fn the_tags_go_round_and_each_leads_to_its_own_line(cx: &mut TestAppContext) {
    let desk = Desk::new(cx);
    let agent = desk.stage.agent("Claude Code");
    let command = |at: usize| format!("echo-both {at}");
    for at in 0..13 {
        desk.run(cx, &agent, "open", &command(at));
        // Each is shown, also in the place of an old one.
        assert_eq!(cx.shown_system_notifications().len(), at + 1);
        turn(cx);
    }
    let shown = cx.shown_system_notifications();
    assert_eq!(shown[0].tag, shown[10].tag);
    assert_eq!(cx.delivered_system_notifications().len(), 10);
    for (at, it) in shown.iter().enumerate().skip(3) {
        let line = desk
            .notices
            .update(cx, |notices, _| notices.opened(&it.tag));
        assert_eq!(line.unwrap().subject, command(at));
    }
    desk.stage.hang_up(agent);
}

#[gpui_kit::test]
fn what_an_earlier_boxfish_left_is_taken_away(cx: &mut TestAppContext) {
    let desk = Desk::new(cx);
    let agent = desk.stage.agent("Claude Code");
    for at in 0..12 {
        desk.run(cx, &agent, "open", &format!("echo-both {at}"));
        turn(cx);
    }
    // Others are not touched: a request that waits, a command that ended, and
    // what a Boxfish with another folder of data tells about.
    let beside = ActionNotices::tags(Path::new("/data/beside"))[3].clone();
    assert!(ActionNotices::owns(&beside));
    let others = ["agent-request", "command-done-7", beside.as_str()].map(String::from);
    for tag in others.clone() {
        cx.update(|cx| {
            cx.show_system_notification(SystemNotification {
                tag: tag.into(),
                title: "Другое".into(),
                body: "Другое".into(),
                actions: Vec::new(),
            })
        });
    }
    assert_eq!(told(cx).len(), 13);
    let (agents, card) = (desk.stage.agents.clone(), desk.stage.card.clone());
    // The next one starts, switched on or off.
    let next = cx.new(|cx| ActionNotices::new(&agents, card, here(), false, cx));
    let left = cx.delivered_system_notifications();
    let left: Vec<_> = left.iter().map(|it| it.tag.to_string()).collect();
    assert_eq!(left, others);
    assert!(
        next.update(cx, |it, _| it.opened(&ActionNotices::tags(here())[3]))
            .is_none()
    );
    desk.stage.hang_up(agent);
}
