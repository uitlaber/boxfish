//! Lines of the journal say when nobody was asked about an action, and why.

mod support;

use boxfish_core::model::{AgentAccess, Environment};
use boxfish_mcp::{Action, Event, Events, JournalEntry, Leave, Limits, PASS_GIVEN, Unasked};
use serde_json::{Value, json};
use std::time::Duration;
use support::common::ServerOptions;
use support::{Agent, Lab, drain, requested, within};

/// Ends with zero on the test server, and this one with three.
const GOOD: &str = "cat /etc/os-release";
const BAD: &str = "echo-both";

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

fn command(host: &str, command: &str) -> Value {
    json!({"host": host, "command": command, "reason": "test"})
}

fn write(host: &str) -> Value {
    json!({"host": host, "path": "/home/tester/note.txt", "content": "x", "reason": "test"})
}

fn journal(events: &mut Events) -> Vec<JournalEntry> {
    let lines = drain(events).into_iter().filter_map(|event| match event {
        Event::Journal(entry) => Some(entry),
        _ => None,
    });
    lines.collect()
}

/// The mark of the one line this call wrote.
async fn mark(
    events: &mut Events,
    agent: &Agent,
    tool: &'static str,
    arguments: Value,
) -> Option<Unasked> {
    journal(events);
    agent.call(tool, arguments).await;
    let lines = journal(events);
    assert_eq!(lines.len(), 1);
    lines[0].unasked
}

fn by(action: Action, by: Leave, done: bool) -> Option<Unasked> {
    Some(Unasked { action, by, done })
}

#[test]
fn a_host_that_allows_everything_marks_each_action() {
    let lab = lab();
    lab.add("open", AgentAccess::Allow);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let events = &mut events;
        let run = Action::RunCommand;
        let host = Leave::Host;
        assert_eq!(
            mark(events, &agent, "run_command", command("open", GOOD)).await,
            by(run, host, true)
        );
        assert_eq!(
            mark(events, &agent, "run_command", command("open", BAD)).await,
            by(run, host, false)
        );
        assert_eq!(
            mark(events, &agent, "write_file", write("open")).await,
            by(Action::WriteFile, host, true)
        );
        // More output than an agent may have: the command is cut off.
        assert_eq!(
            mark(events, &agent, "run_command", command("open", "big 400000")).await,
            by(run, host, false)
        );
        let nowhere = json!({"host": "open", "path": "/no/such/x", "content": "x", "reason": "t"});
        assert_eq!(
            mark(events, &agent, "write_file", nowhere).await,
            by(Action::WriteFile, host, false)
        );
        let folder = json!({"host": "open", "path": "/home/tester", "reason": "test"});
        let read = mark(events, &agent, "list_dir", folder).await.unwrap();
        assert!(read.action.only_reads());
        let about = json!({"host": "open", "reason": "test"});
        assert_eq!(
            mark(events, &agent, "server_info", about).await.unwrap().by,
            Leave::Probe
        );
        // Refused before the gate: nothing went anywhere.
        assert_eq!(
            mark(events, &agent, "run_command", command("nowhere", GOOD)).await,
            None
        );
    });
}

#[test]
fn a_rule_marks_what_comes_after_the_answer() {
    let lab = lab();
    lab.add("shop", AgentAccess::Ask);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        for answer in ["once", "deny", "always"] {
            let call = agent.start("run_command", command("shop", GOOD));
            let id = requested(&mut events).await.id;
            match answer {
                "once" => lab.broker.approve(id).unwrap(),
                "deny" => lab.broker.deny(id).unwrap(),
                _ => drop(lab.broker.allow_always(id).unwrap()),
            }
            within(call).await.unwrap();
            assert_eq!(journal(&mut events)[0].unasked, None, "{answer}");
        }
        assert_eq!(
            mark(&mut events, &agent, "run_command", command("shop", GOOD)).await,
            by(Action::RunCommand, Leave::Rule, true)
        );
        // The mark is for the moment: the file does not have it.
        assert!(lab.reopen().journal(1)[0].unasked.is_none());
    });
}

#[test]
fn a_temporary_permission_marks_what_was_not_on_the_card() {
    let lab = lab();
    let host = lab.add("prod", AgentAccess::Ask);
    lab.edit(&host.id, |host| {
        host.set_environment(Environment::Production)
    });
    lab.broker.hosts_changed();
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let waits = agent.start("write_file", write("prod"));
        requested(&mut events).await;
        let call = agent.start("run_command", command("prod", GOOD));
        let id = requested(&mut events).await.id;
        lab.broker
            .approve_for(id, Duration::from_secs(900))
            .unwrap();
        within(waits).await.unwrap().json();
        within(call).await.unwrap().json();
        let lines = journal(&mut events);
        assert!(lines.iter().any(|line| line.action == PASS_GIVEN));
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().all(|line| line.unasked.is_none()));

        assert_eq!(
            mark(&mut events, &agent, "run_command", command("prod", GOOD)).await,
            by(Action::RunCommand, Leave::Pass, true)
        );
        for (word, action) in [
            ("stop", Action::DockerStop),
            ("start", Action::DockerStart),
            ("restart", Action::DockerRestart),
        ] {
            let arguments = json!({"host": "prod", "container": "shop-worker", "action": word,
                                   "reason": "test"});
            assert_eq!(
                mark(&mut events, &agent, "docker_action", arguments).await,
                by(action, Leave::Pass, true)
            );
        }
    });
}

#[test]
fn a_container_for_one_job_that_ended_well_is_a_success() {
    let lab = lab();
    let host = lab.add("prod", AgentAccess::Ask);
    lab.edit(&host.id, |host| {
        host.set_environment(Environment::Production)
    });
    lab.broker.hosts_changed();
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let call = agent.start("run_command", command("prod", GOOD));
        let id = requested(&mut events).await.id;
        lab.broker
            .approve_for(id, Duration::from_secs(900))
            .unwrap();
        within(call).await.unwrap().json();
        for (word, action) in [
            ("start", Action::DockerStart),
            ("restart", Action::DockerRestart),
        ] {
            for (code, done) in [(0, true), (1, false), (137, false)] {
                lab.server.state.docker.lock().unwrap().ends_with = Some(code);
                let arguments = json!({"host": "prod", "container": "shop-worker",
                                       "action": word, "reason": "test"});
                assert_eq!(
                    mark(&mut events, &agent, "docker_action", arguments).await,
                    by(action, Leave::Pass, done),
                    "{word} {code}"
                );
            }
        }
    });
}
