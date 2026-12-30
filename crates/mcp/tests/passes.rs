//! Temporary permissions on production hosts: what they open, for whom and
//! until when. The clocks of the broker are moved by hand, nobody waits.

mod support;

use boxfish_core::model::{AgentAccess, Environment, Host};
use boxfish_mcp::{
    Closing, ConnectAnswer, ConnectAsk, DecisionError, Event, Events, JournalEntry, Limits,
    Outcome, PASS_ENDED, PASS_GIVEN, PASS_TERMS, Pass, RequestId,
};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::Duration;
use support::common::ServerOptions;
use support::{Agent, Lab, Reply, asked, closed, drain, question, requested, within};
use tokio::task::JoinHandle;

const NOTE: &str = "/home/tester/note.txt";
const QUARTER: Duration = Duration::from_secs(15 * 60);

fn lab() -> Lab {
    let limits = Limits {
        settle_step: Duration::from_millis(20),
        settle_for: Duration::from_secs(2),
        ..Limits::default()
    };
    let lab = Lab::with(ServerOptions::default(), limits);
    lab.trust();
    lab.server.state.docker.lock().unwrap().demo();
    lab
}

fn production(lab: &Lab, name: &str) -> Host {
    let host = lab.add(name, AgentAccess::Ask);
    lab.edit(&host.id, |host| {
        host.set_environment(Environment::Production)
    });
    lab.broker.hosts_changed();
    host
}

fn command(host: &str, command: &str) -> Value {
    json!({"host": host, "command": command, "reason": "test"})
}

fn write(host: &str, content: &str) -> Value {
    json!({"host": host, "path": NOTE, "content": content, "reason": "test"})
}

fn container(host: &str, action: &str) -> Value {
    json!({"host": host, "container": "shop-worker", "action": action, "reason": "test"})
}

/// The agent asks for a command on the host, and the person answers with a
/// temporary permission.
async fn give(lab: &Lab, agent: &Agent, host: &str, term: Duration) -> Pass {
    let mut events = lab.broker.subscribe();
    let call = agent.start("run_command", command(host, "echo-both"));
    let request = requested(&mut events).await;
    lab.broker.approve_for(request.id, term).unwrap();
    within(call).await.unwrap().json();
    lab.broker.passes().pop().unwrap()
}

/// The agent has to ask again. The request is taken away.
async fn asks(lab: &Lab, agent: &Agent, host: &str) {
    let mut events = lab.broker.subscribe();
    let call = agent.start("write_file", write(host, "must not be written"));
    let request = requested(&mut events).await;
    assert!(!call.is_finished());
    lab.broker.deny(request.id).unwrap();
    within(call).await.unwrap().error();
}

async fn goes(lab: &Lab, agent: &Agent, host: &str) {
    let mut events = lab.broker.subscribe();
    let reply = agent.call("run_command", command(host, "echo-both")).await;
    assert_eq!(reply.json()["exit_code"], 3);
    assert_eq!(asked(&drain(&mut events)), 0);
}

/// A command that is on the server and stays there.
async fn start_sleeping(lab: &Lab, agent: &Agent, arguments: Value) -> JoinHandle<Reply> {
    let before = lab.server.state.execs.load(Ordering::SeqCst);
    let call = agent.start("run_command", arguments);
    on_server(lab, before + 1).await;
    call
}

async fn on_server(lab: &Lab, commands: usize) {
    within(async {
        while lab.server.state.execs.load(Ordering::SeqCst) < commands {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

/// The server was told to end so many commands: nobody listening to them is
/// not enough.
async fn told_to_end(lab: &Lab, commands: usize) {
    let signals = || lab.server.state.signals.lock().unwrap().clone();
    within(async {
        while signals().len() < commands {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert_eq!(signals(), vec!["TERM"; commands]);
}

/// The next line of the journal with this action.
async fn line(events: &mut Events, action: &str) -> JournalEntry {
    within(async {
        loop {
            match events.recv().await.expect("the broker is gone") {
                Event::Journal(entry) if entry.action == action => return entry,
                _ => {}
            }
        }
    })
    .await
}

#[test]
fn everything_runs_and_what_waited_goes_at_once() {
    let lab = lab();
    lab.put("/home/tester/readme.txt", b"hello");
    let prod = production(&lab, "prod");
    production(&lab, "other");
    lab.open_terminal(&prod, "$ uptime\n");
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let first = agent.start("write_file", write("prod", "waited"));
        let first_id = requested(&mut events).await.id;
        let second = agent.start("run_command", command("prod", "echo-both"));
        let second_id = requested(&mut events).await.id;
        let elsewhere = agent.start("run_command", command("other", "echo-both"));
        let elsewhere_id = requested(&mut events).await.id;

        lab.broker.approve_for(second_id, QUARTER).unwrap();
        let pass = lab.broker.passes().pop().unwrap();
        assert_eq!((pass.host_id.as_str(), pass.term), (&*prod.id, QUARTER));
        for id in [first_id, second_id] {
            let how = Closing::AllowedForTime(pass.id);
            assert_eq!(closed(&mut events).await, (id, how));
        }
        within(first).await.unwrap().json();
        within(second).await.unwrap().json();
        assert_eq!(lab.file(NOTE).unwrap(), b"waited");
        // The other host was not named, so it still waits.
        assert!(!elsewhere.is_finished());
        assert_eq!(lab.broker.pending().len(), 1);
        lab.broker.deny(elsewhere_id).unwrap();
        within(elsewhere).await.unwrap().error();

        drain(&mut events);
        let host = json!({"host": "prod", "reason": "test"});
        let path = |path: &str| json!({"host": "prod", "path": path, "reason": "test"});
        let logs = json!({"host": "prod", "container": "shop-worker", "reason": "test"});
        let calls = [
            ("run_command", command("prod", "echo-both")),
            ("list_dir", path("/home/tester")),
            ("read_file", path("/home/tester/readme.txt")),
            ("write_file", write("prod", "by the pass")),
            ("read_terminal", host),
            ("docker_logs", logs),
            ("docker_action", container("prod", "stop")),
            ("docker_action", container("prod", "start")),
            ("docker_action", container("prod", "restart")),
        ];
        let count = calls.len();
        for (tool, arguments) in calls {
            agent.call(tool, arguments).await.json();
        }
        assert_eq!(lab.file(NOTE).unwrap(), b"by the pass");
        assert_eq!(asked(&drain(&mut events)), 0);

        // The journal: given first, then what ran by it, each line marked.
        let journal = lab.broker.journal(100);
        let given = &journal[0];
        assert_eq!(given.action, PASS_GIVEN);
        assert_eq!(given.subject, "Разрешено всё на 15 минут");
        assert_eq!(
            (given.detail.as_str(), given.host.as_str(), given.pass),
            ("выдано тобой", "prod", true)
        );
        let by_pass: Vec<_> = journal[1..].iter().filter(|line| line.pass).collect();
        assert_eq!(by_pass.len(), count + 2);
        for line in by_pass {
            assert_eq!(line.detail, "по временному разрешению");
            assert_eq!((line.outcome, line.phone), (Outcome::Done, false));
        }
        assert!(
            journal
                .iter()
                .any(|line| line.host == "other" && !line.pass)
        );
    });
}

#[test]
fn a_failure_by_the_pass_is_marked_too() {
    let lab = lab();
    production(&lab, "prod");
    lab.run(async {
        let agent = lab.agent("claude-code").await;
        give(&lab, &agent, "prod", QUARTER).await;
        let missing = json!({"host": "prod", "path": "/no/such", "reason": "test"});
        agent.call("read_file", missing).await.error();
        let line = lab.broker.journal(1).remove(0);
        assert_eq!((line.outcome, line.pass), (Outcome::Failed, true));
        assert!(line.detail.starts_with("по временному разрешению, "));
    });
}

#[test]
fn it_belongs_to_one_connection_and_one_host() {
    let lab = lab();
    production(&lab, "prod");
    production(&lab, "other");
    lab.run(async {
        let agent = lab.agent("claude-code").await;
        give(&lab, &agent, "prod", QUARTER).await;
        goes(&lab, &agent, "prod").await;
        asks(&lab, &agent, "other").await;
        // The name is what the agent says about itself, and means nothing.
        let namesake = lab.agent("claude-code").await;
        asks(&lab, &namesake, "prod").await;
        goes(&lab, &agent, "prod").await;

        // What another agent has waiting is not let through either.
        let mut events = lab.broker.subscribe();
        lab.broker.take_back(lab.broker.passes()[0].id);
        let theirs = namesake.start("write_file", write("prod", "x"));
        let theirs_id = requested(&mut events).await.id;
        give(&lab, &agent, "prod", QUARTER).await;
        assert!(!theirs.is_finished());
        lab.broker.deny(theirs_id).unwrap();
        within(theirs).await.unwrap().error();
        assert_eq!(lab.file(NOTE), None);
    });
}

#[test]
fn it_ends_with_the_connection() {
    let lab = lab();
    production(&lab, "prod");
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        give(&lab, &agent, "prod", QUARTER).await;
        agent.hang_up().await;
        let ended = line(&mut events, PASS_ENDED).await;
        assert_eq!(
            (ended.detail.as_str(), ended.agent.as_str(), ended.pass),
            ("агент отключился", "claude-code", true)
        );
        assert!(lab.broker.passes().is_empty());
        let again = lab.agent("claude-code").await;
        asks(&lab, &again, "prod").await;
    });
}

#[test]
fn the_term_is_from_a_minute_to_a_day() {
    let lab = lab();
    production(&lab, "prod");
    let minute = Duration::from_secs(60);
    let hour = 60 * minute;
    assert_eq!(PASS_TERMS, (minute, 24 * hour));
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        for good in [minute, 24 * hour] {
            drain(&mut events);
            let call = agent.start("run_command", command("prod", "echo-both"));
            let id = requested(&mut events).await.id;
            for bad in [
                Duration::ZERO,
                minute - Duration::from_secs(1),
                24 * hour + Duration::from_secs(1),
                25 * hour,
                Duration::MAX,
            ] {
                let refused = lab.broker.approve_for(id, bad);
                assert_eq!(refused, Err(DecisionError::BadTerm));
            }
            assert!(lab.broker.passes().is_empty());
            assert_eq!(lab.broker.pending().len(), 1);
            lab.broker.approve_for(id, good).unwrap();
            within(call).await.unwrap().json();
            lab.hands.pass(good.as_secs() - 20);
            goes(&lab, &agent, "prod").await;
            lab.hands.pass(20);
            asks(&lab, &agent, "prod").await;
        }
        let refused = lab.broker.approve_for(RequestId(1 << 40), minute);
        assert_eq!(refused, Err(DecisionError::Gone));
    });
}

#[test]
fn the_end_of_the_term_is_written_down_by_itself() {
    let lab = lab();
    production(&lab, "prod");
    lab.run(async {
        let agent = lab.agent("claude-code").await;
        let pass = give(&lab, &agent, "prod", QUARTER).await;
        assert!(pass.left <= QUARTER && pass.left > QUARTER - Duration::from_secs(60));
        let mut events = lab.broker.subscribe();
        lab.hands.pass(15 * 60);
        // Not shown any more, whether or not it is written down already.
        assert!(lab.broker.passes().is_empty());
        let ended = line(&mut events, PASS_ENDED).await;
        assert_eq!(ended.detail, "вышел срок");
        assert_eq!(ended.subject, "Временное разрешение кончилось");
        assert!(!lab.broker.take_back(pass.id));
    });
}

#[test]
fn neither_sleep_nor_a_clock_put_back_makes_it_longer() {
    let lab = lab();
    production(&lab, "prod");
    lab.run(async {
        let agent = lab.agent("claude-code").await;
        // The computer slept: only the clock on the wall went on.
        give(&lab, &agent, "prod", QUARTER).await;
        lab.hands.wall(14 * 60);
        goes(&lab, &agent, "prod").await;
        lab.hands.wall(60);
        asks(&lab, &agent, "prod").await;

        // The clock was put back: the time awake still counts.
        give(&lab, &agent, "prod", QUARTER).await;
        lab.hands.wall(-3 * 60 * 60);
        let left = lab.broker.passes()[0].left;
        assert!(left <= QUARTER, "{left:?}");
        lab.hands.pass(14 * 60);
        goes(&lab, &agent, "prod").await;
        lab.hands.pass(60);
        asks(&lab, &agent, "prod").await;

        // Put back, and then it slept: neither clock alone would tell.
        give(&lab, &agent, "prod", QUARTER).await;
        lab.hands.wall(-3 * 60 * 60);
        goes(&lab, &agent, "prod").await;
        lab.hands.wall(15 * 60);
        asks(&lab, &agent, "prod").await;
        assert_eq!(lab.file(NOTE), None);
    });
}

#[test]
fn the_time_is_checked_again_right_before_the_action() {
    // No trusted key: connecting stops at the question about the server key.
    let lab = Lab::new();
    let prod = production(&lab, "prod");
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        type Change = fn(&Lab, &str);
        let changes: [(Change, &str); 4] = [
            (|lab, _| lab.hands.pass(15 * 60), "ended"),
            (|lab, _| lab.hands.wall(15 * 60), "ended"),
            (
                |lab, _| {
                    lab.broker.take_back(lab.broker.passes()[0].id);
                },
                "cut this action short",
            ),
            (
                // Off and on again within one look of the broker.
                |lab, id| {
                    lab.edit(id, |host| host.set_environment(Environment::Test));
                    lab.broker.hosts_changed();
                    lab.edit(id, |host| host.set_environment(Environment::Production));
                },
                "ended",
            ),
        ];
        for (change, words) in changes {
            let call = agent.start("write_file", write("prod", "late"));
            let request = requested(&mut events).await;
            lab.broker.approve_for(request.id, QUARTER).unwrap();
            // The pass does not answer it: only the person can.
            let asked = question(&mut events).await;
            assert!(matches!(asked.ask, ConnectAsk::HostKey(_)));
            change(&lab, &prod.id);
            // Taken back, there is nothing left to answer.
            lab.broker
                .answer_connect(asked.id, ConnectAnswer::TrustHostKey(true));
            let reply = within(call).await.unwrap();
            assert!(reply.error().contains(words), "{}", reply.text);
            assert!(lab.broker.passes().is_empty());
            // The next round meets the server for the first time again.
            let _ = std::fs::remove_file(lab.dir.path().join("known_hosts"));
            lab.broker.stop_all();
            lab.broker.resume();
        }
        assert_eq!(lab.file(NOTE), None);
    });
}

#[test]
fn what_has_begun_goes_on_after_the_term() {
    let lab = lab();
    production(&lab, "prod");
    lab.run(async {
        let agent = lab.agent("claude-code").await;
        give(&lab, &agent, "prod", QUARTER).await;
        let mut events = lab.broker.subscribe();
        let mut arguments = command("prod", "sleep 120");
        arguments["timeout_seconds"] = 3.into();
        let call = start_sleeping(&lab, &agent, arguments).await;
        lab.hands.pass(15 * 60);
        // Any call makes the broker look at the clocks at once.
        let nowhere = command("nowhere", "echo-both");
        agent.call("run_command", nowhere).await.error();
        assert_eq!(line(&mut events, PASS_ENDED).await.detail, "вышел срок");
        assert!(!call.is_finished());
        // It ended by its own time limit, not by the pass.
        let reply = within(call).await.unwrap();
        assert!(reply.error().contains("did not finish in 3 s"));
        assert!(lab.server.state.signals.lock().unwrap().is_empty());
    });
}

#[test]
fn taking_it_back_cuts_what_runs_by_it_and_nothing_else() {
    let lab = lab();
    production(&lab, "prod");
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let other = lab.agent("claude-code").await;

        // Allowed one by one, before there was a pass.
        let single = agent.start("run_command", command("prod", "sleep 120"));
        let id = requested(&mut events).await.id;
        lab.broker.approve(id).unwrap();
        on_server(&lab, 1).await;

        let pass = give(&lab, &agent, "prod", QUARTER).await;
        let theirs = give(&lab, &other, "prod", QUARTER).await;
        let by_pass = start_sleeping(&lab, &agent, command("prod", "sleep 121")).await;
        let by_theirs = start_sleeping(&lab, &other, command("prod", "sleep 122")).await;
        assert_eq!(lab.broker.passes().len(), 2);

        drain(&mut events);
        assert!(lab.broker.take_back(pass.id));
        assert!(!lab.broker.take_back(pass.id));
        let reply = within(by_pass).await.unwrap();
        assert!(reply.error().contains("cut this action short"));
        assert_eq!(line(&mut events, PASS_ENDED).await.detail, "забрано тобой");
        let cut = line(&mut events, "run_command").await;
        assert_eq!((cut.outcome, cut.pass), (Outcome::Stopped, true));
        told_to_end(&lab, 1).await;

        assert!(!single.is_finished() && !by_theirs.is_finished());
        assert_eq!(lab.broker.passes()[0].id, theirs.id);
        goes(&lab, &other, "prod").await;
        asks(&lab, &agent, "prod").await;
        assert!(!single.is_finished() && !by_theirs.is_finished());
        lab.broker.stop_all();
        within(single).await.unwrap().error();
        within(by_theirs).await.unwrap().error();
        // What was allowed by itself goes on on the server.
        told_to_end(&lab, 2).await;
    });
}

#[test]
fn a_withdrawn_command_is_ended_only_when_it_runs_by_the_pass() {
    let lab = lab();
    production(&lab, "prod");
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let sleep = || agent.withdrawable("run_command", command("prod", "sleep 120"));

        // Allowed by itself: it goes on on the server, as on any other host.
        let single = sleep().await;
        let id = requested(&mut events).await.id;
        lab.broker.approve(id).unwrap();
        on_server(&lab, 1).await;
        single.cancel(None).await.unwrap();
        let entry = line(&mut events, "run_command").await;
        assert_eq!((entry.outcome, entry.pass), (Outcome::Cancelled, false));
        // The same connection carries all of it: a signal sent for that
        // command would be there before the answers to these.
        give(&lab, &agent, "prod", QUARTER).await;
        for _ in 0..3 {
            goes(&lab, &agent, "prod").await;
        }
        assert!(lab.server.state.signals.lock().unwrap().is_empty());

        let before = lab.server.state.execs.load(Ordering::SeqCst);
        let by_pass = sleep().await;
        on_server(&lab, before + 1).await;
        by_pass.cancel(None).await.unwrap();
        told_to_end(&lab, 1).await;
    });
}

#[test]
fn stop_all_ends_it_and_resume_does_not_bring_it_back() {
    let lab = lab();
    production(&lab, "prod");
    lab.run(async {
        let agent = lab.agent("claude-code").await;
        give(&lab, &agent, "prod", QUARTER).await;
        let mut events = lab.broker.subscribe();
        let call = start_sleeping(&lab, &agent, command("prod", "sleep 120")).await;
        lab.broker.stop_all();
        assert!(within(call).await.unwrap().error().contains("stopped"));
        // The connection is closed too, but not before the command is ended.
        told_to_end(&lab, 1).await;
        assert_eq!(
            line(&mut events, PASS_ENDED).await.detail,
            "остановлено тобой"
        );
        assert!(lab.broker.passes().is_empty());
        lab.broker.resume();
        assert!(lab.broker.passes().is_empty());
        asks(&lab, &agent, "prod").await;
    });
}

#[test]
fn a_host_that_changed_has_no_pass() {
    let lab = lab();
    let prod = production(&lab, "prod");
    let gate = lab.add("gate", AgentAccess::None);
    let id = prod.id.as_str();
    let gate_id = gate.id.clone();
    type Edit<'a> = Box<dyn Fn(&mut Host) + 'a>;
    let edits: [(Edit, &str); 6] = [
        (
            Box::new(|h| h.address = "localhost".into()),
            "хост изменился",
        ),
        (Box::new(|h| h.user = "root".into()), "хост изменился"),
        (Box::new(|h| h.port += 1), "хост изменился"),
        (
            Box::new(|h| h.via = Some(gate_id.clone())),
            "хост изменился",
        ),
        (
            Box::new(|h| h.set_environment(Environment::Test)),
            "хост изменился",
        ),
        (
            Box::new(|h| h.set_agent_access(AgentAccess::None)),
            "хост удалён или скрыт",
        ),
    ];
    let now = || {
        let hosts = lab.desk.hosts.lock().unwrap();
        hosts.iter().find(|h| h.id == id).unwrap().clone()
    };
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let before = now();
        for (edit, why) in &edits {
            give(&lab, &agent, "prod", QUARTER).await;
            // What does not lead elsewhere takes nothing away.
            lab.edit(id, |host| host.group = "Группа".into());
            lab.broker.hosts_changed();
            goes(&lab, &agent, "prod").await;

            lab.edit(id, edit);
            lab.broker.hosts_changed();
            assert!(lab.broker.passes().is_empty(), "{why}");
            assert_eq!(line(&mut events, PASS_ENDED).await.detail, *why);
            // As it was before, and still without the permission.
            lab.edit(id, |host| *host = before.clone());
            lab.broker.hosts_changed();
            asks(&lab, &agent, "prod").await;
        }

        give(&lab, &agent, "prod", QUARTER).await;
        let hosts = std::mem::take(&mut *lab.desk.hosts.lock().unwrap());
        lab.broker.hosts_changed();
        *lab.desk.hosts.lock().unwrap() = hosts;
        asks(&lab, &agent, "prod").await;

        // Edited behind the back of the broker: the next call finds out.
        give(&lab, &agent, "prod", QUARTER).await;
        lab.edit(id, |host| host.user = "root".into());
        asks(&lab, &agent, "prod").await;
        assert!(lab.broker.passes().is_empty());
    });
}

#[test]
fn a_new_name_of_the_host_is_shown() {
    let lab = lab();
    let prod = production(&lab, "prod");
    lab.run(async {
        let agent = lab.agent("claude-code").await;
        give(&lab, &agent, "prod", QUARTER).await;
        lab.edit(&prod.id, |host| host.name = "shop".into());
        lab.broker.hosts_changed();
        assert_eq!(lab.broker.passes()[0].host_name, "shop");
        goes(&lab, &agent, "shop").await;
    });
}

#[test]
fn the_person_is_confirmed_before_it_is_given() {
    let lab = lab();
    production(&lab, "prod");
    lab.broker.require_person(true);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let call = agent.start("run_command", command("prod", "echo-both"));
        let id = requested(&mut events).await.id;
        let refused = lab.broker.approve_for(id, QUARTER);
        assert_eq!(refused, Err(DecisionError::Unconfirmed));
        assert!(lab.broker.passes().is_empty() && !call.is_finished());
        assert_eq!(lab.broker.pending().len(), 1);
        // The question may take long: the time runs from the answer.
        lab.hands.pass(200);
        lab.broker.approve_for_confirmed(id, QUARTER).unwrap();
        assert!(lab.broker.passes()[0].left > QUARTER - Duration::from_secs(60));
        within(call).await.unwrap().json();
        goes(&lab, &agent, "prod").await;
    });
}

#[test]
fn the_phone_allows_one_request_and_never_a_term() {
    let lab = lab();
    production(&lab, "prod");
    let phone = lab.broker.phone_desk().unwrap();
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let call = agent.start("run_command", command("prod", "echo-both"));
        let id = requested(&mut events).await.id;
        phone.first_tap(id).unwrap();
        phone.approve(id).unwrap();
        within(call).await.unwrap().json();
        assert!(lab.broker.passes().is_empty());
        assert!(!lab.broker.journal(1)[0].pass);
        asks(&lab, &agent, "prod").await;
    });
}

#[test]
fn only_production_hosts_have_it() {
    let lab = lab();
    let web = lab.add("web", AgentAccess::Ask);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let call = agent.start("run_command", command("web", "echo-both"));
        let id = requested(&mut events).await.id;
        let refused = lab.broker.approve_for(id, QUARTER);
        assert_eq!(refused, Err(DecisionError::NotProduction));
        assert!(!call.is_finished());
        // Marked as production meanwhile: this request is gone altogether.
        lab.edit(&web.id, |host| {
            host.set_environment(Environment::Production)
        });
        let refused = lab.broker.approve_for(id, QUARTER);
        assert_eq!(refused, Err(DecisionError::Gone));
        within(call).await.unwrap().error();
        assert!(lab.broker.passes().is_empty());
    });
}

#[test]
fn it_is_not_on_disk_and_a_restart_ends_it() {
    let lab = lab();
    production(&lab, "prod");
    lab.run(async {
        let agent = lab.agent("claude-code").await;
        give(&lab, &agent, "prod", QUARTER).await;
        let restarted = lab.reopen();
        assert!(restarted.passes().is_empty() && restarted.rules().is_empty());
        let mut events = restarted.subscribe();
        let again = lab.agent_of(&restarted, "claude-code").await;
        let call = again.start("run_command", command("prod", "echo-both"));
        let id = requested(&mut events).await.id;
        restarted.deny(id).unwrap();
        within(call).await.unwrap().error();
        // The old journal and the new lines are read alike.
        let journal = restarted.journal(100);
        assert!(journal.iter().any(|line| line.action == PASS_GIVEN));
        assert!(!lab.data_dir().join("agent-rules.json").exists());
    });
}

/// Nothing the agent is told says that it has a pass, and the limits stay.
#[test]
fn the_agent_is_not_told_and_the_limits_hold() {
    let lab = lab();
    production(&lab, "prod");
    lab.run(async {
        let agent = lab.agent("claude-code").await;
        agent.call("list_hosts", json!({})).await.json();
        let pass = give(&lab, &agent, "prod", QUARTER).await;
        let during = agent.call("list_hosts", json!({})).await;
        assert_eq!(during.json()["hosts"][0]["access"], "ask");
        // With a permission nobody is asked, so it promises no question.
        let note = during.json()["note"].to_string();
        assert!(note.contains("docker_action, which may wait"), "{note}");
        lab.broker.take_back(pass.id);
        let after = agent.call("list_hosts", json!({})).await;
        assert_eq!(during.text, after.text);
        give(&lab, &agent, "prod", QUARTER).await;

        let huge = "x".repeat(1024 * 1024 + 1);
        let reply = agent.call("write_file", write("prod", &huge)).await;
        assert!(reply.error().contains("too large"));
        let look = || agent.call("server_info", json!({"host": "prod", "reason": "r"}));
        for _ in 0..6 {
            look().await.json();
        }
        assert!(look().await.error().contains("too often"));
        // A look needs no permission, so it is not marked as one.
        assert!(lab.broker.journal(2).iter().all(|line| !line.pass));

        // The container is still the one that was looked up.
        let mut stop = container("prod", "stop");
        stop["container"] = "no-such".into();
        agent.call("docker_action", stop).await.error();
        agent
            .call("docker_action", container("prod", "stop"))
            .await
            .json();
        let mut docker = lab.server.state.docker.lock().unwrap();
        let id = docker.get("shop-worker").id.clone();
        assert!(docker.commands.contains(&format!("docker stop {id}")));
    });
}
