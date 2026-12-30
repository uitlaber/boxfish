//! Agents while the store of saved secrets asks the person, as the Keychain of
//! macOS does: the wait has an end, it says its reason, and nothing runs after
//! the agent was told that it did not.

mod support;

use boxfish_core::model::{AgentAccess, AuthMethod};
use boxfish_mcp::{
    ConnectAnswer, ConnectAsk, ConnectQuestion, Event, Events, Finish, Limits, Outcome, QuestionId,
};
use russh::keys::{Algorithm, ssh_key::LineEnding};
use serde_json::{Value, json};
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};
use support::common::{ServerOptions, new_key, store::Mood};
use support::{Lab, question, requested, within};

/// Only macOS has a keychain for the agent to hear of.
fn assert_names_no_keychain(error: &str) {
    if cfg!(not(target_os = "macos")) {
        assert!(
            !error.contains("Mac") && !error.contains("keychain"),
            "{error}"
        );
    }
}

fn command(host: &str) -> Value {
    json!({"host": host, "command": "echo-both", "reason": "look"})
}

fn lab(wait: Duration) -> Lab {
    let lab = Lab::with(
        ServerOptions::default(),
        Limits {
            store_wait: wait,
            ..Limits::default()
        },
    );
    lab.trust();
    lab
}

const SHORT: Duration = Duration::from_secs(2);
const LONG: Duration = Duration::from_secs(60);

fn executed(lab: &Lab) -> usize {
    lab.server.state.execs.load(SeqCst)
}

async fn asks_store(events: &mut Events) -> ConnectQuestion {
    let asked = question(events).await;
    assert_eq!(asked.ask, ConnectAsk::Store);
    asked
}

async fn closed(events: &mut Events) -> (QuestionId, bool) {
    within(async {
        loop {
            if let Some(Event::ConnectQuestionClosed { id, answered }) = events.recv().await {
                return (id, answered);
            }
        }
    })
    .await
}

async fn finished(events: &mut Events) -> Finish {
    within(async {
        loop {
            if let Some(Event::Finished { end, .. }) = events.recv().await {
                return end;
            }
        }
    })
    .await
}

#[test]
fn an_allowed_request_waits_for_the_store_and_runs_when_it_answers_in_time() {
    let lab = lab(LONG);
    let host = lab.add("web", AgentAccess::Ask);
    let store = lab.keep_in_store(Mood::Silent, &[&host]);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let call = agent.start("run_command", command("web"));
        let request = requested(&mut events).await;
        lab.broker.approve(request.id).unwrap();
        let asked = asks_store(&mut events).await;
        assert_eq!(asked.host_id, host.id);
        assert_eq!(executed(&lab), 0);
        store.turn(Mood::Answers);
        assert_eq!(closed(&mut events).await, (asked.id, true));
        let reply = within(call).await.unwrap();
        assert_eq!(reply.json()["exit_code"], 3);
        assert_eq!(executed(&lab), 1);
    });
}

#[test]
fn nothing_runs_once_the_agent_was_told_that_the_store_kept_silent() {
    let lab = lab(SHORT);
    let host = lab.add("web", AgentAccess::Ask);
    let store = lab.keep_in_store(Mood::Silent, &[&host]);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        // Two at once: the second does not begin the wait all over again.
        let started = Instant::now();
        let calls = [(); 2].map(|()| agent.start("run_command", command("web")));
        for _ in &calls {
            let request = requested(&mut events).await;
            lab.broker.approve(request.id).unwrap();
        }
        let asked = asks_store(&mut events).await;
        assert_eq!(closed(&mut events).await, (asked.id, false));
        assert_eq!(finished(&mut events).await, Finish::StoreSilent);
        for call in calls {
            let reply = within(call).await.unwrap();
            let error = reply.error();
            assert!(error.contains("Nothing was run"), "{error}");
            assert!(error.contains(" 2 s"), "{error}");
            assert_names_no_keychain(error);
            assert!(error.is_ascii(), "{error}");
        }
        assert!(started.elapsed() < SHORT * 2, "{:?}", started.elapsed());
        assert_eq!(store.calls().len(), 1);

        store.turn(Mood::Answers);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(executed(&lab), 0);
        assert_eq!(lab.server.state.accepted.load(SeqCst), 0);
        let journal = lab.broker.journal(2);
        assert!(journal.iter().all(|entry| entry.outcome == Outcome::Failed));

        // Asked again, it goes well.
        let call = agent.start("run_command", command("web"));
        let request = requested(&mut events).await;
        lab.broker.approve(request.id).unwrap();
        assert_eq!(within(call).await.unwrap().json()["exit_code"], 3);
    });
}

#[test]
fn a_refusal_is_said_at_once_and_asks_nobody_for_the_password() {
    let lab = lab(LONG);
    let host = lab.add("web", AgentAccess::Ask);
    lab.keep_in_store(Mood::Refuses, &[&host]);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let call = agent.start("run_command", command("web"));
        let request = requested(&mut events).await;
        lab.broker.approve(request.id).unwrap();
        let reply = within(call).await.unwrap();
        assert!(reply.error().contains("did not let Boxfish use"));
        assert_names_no_keychain(reply.error());
        assert_eq!(executed(&lab), 0);
        let seen = support::drain(&mut events);
        assert!(!seen.iter().any(|e| matches!(e, Event::ConnectQuestion(_))));
        let ended = |e: &Event| {
            matches!(
                e,
                Event::Finished {
                    end: Finish::StoreRefused,
                    ..
                }
            )
        };
        assert!(seen.iter().any(ended));
    });
}

#[test]
fn a_host_that_needs_no_store_is_not_held_up_by_the_question_about_another() {
    let key = new_key(Algorithm::Ed25519);
    let lab = Lab::with(
        ServerOptions {
            authorized: vec![key.public_key().clone()],
            ..ServerOptions::default()
        },
        Limits::default(),
    );
    lab.trust();
    let web = lab.add("web", AgentAccess::Allow);
    let mut keyed = lab.host("keyed", AgentAccess::Allow);
    keyed.auth = AuthMethod::Key;
    let path = lab.dir.path().join("plain_key");
    std::fs::write(&path, key.to_openssh(LineEnding::LF).unwrap().as_bytes()).unwrap();
    keyed.key_path = path.display().to_string();
    lab.desk.hosts.lock().unwrap().push(keyed);
    let store = lab.keep_in_store(Mood::Silent, &[&web]);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let stuck = agent.start("run_command", command("web"));
        let asked = asks_store(&mut events).await;
        let reply = agent.call("run_command", command("keyed")).await;
        assert_eq!(reply.json()["exit_code"], 3);
        assert!(!stuck.is_finished());

        // The person gives the wait up at the computer.
        assert!(
            !lab.broker
                .answer_connect(asked.id, ConnectAnswer::Secret(None))
        );
        assert!(lab.broker.answer_connect(asked.id, ConnectAnswer::GiveUp));
        assert_eq!(closed(&mut events).await, (asked.id, false));
        within(stuck).await.unwrap().error();
        store.turn(Mood::Answers);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(executed(&lab), 1);
    });
}

#[test]
fn stopping_and_editing_the_host_count_while_the_store_is_waited_for() {
    let lab = lab(LONG);
    let host = lab.add("web", AgentAccess::Ask);
    let store = lab.keep_in_store(Mood::Silent, &[&host]);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let call = agent.start("run_command", command("web"));
        let request = requested(&mut events).await;
        lab.broker.approve(request.id).unwrap();
        asks_store(&mut events).await;
        lab.broker.stop_all();
        assert!(within(call).await.unwrap().error().contains("stopped"));
        lab.broker.resume();

        // Allowed for an ordinary host, which is a production one by the time
        // the store answers.
        let call = agent.start("run_command", command("web"));
        let request = requested(&mut events).await;
        lab.broker.approve(request.id).unwrap();
        asks_store(&mut events).await;
        lab.edit(&host.id, |host| {
            host.environment = boxfish_core::model::Environment::Production;
        });
        store.turn(Mood::Answers);
        assert!(within(call).await.unwrap().error().contains("changed"));
        assert_eq!(executed(&lab), 0);
    });
}
