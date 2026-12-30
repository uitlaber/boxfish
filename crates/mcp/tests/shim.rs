//! The whole path an agent takes: an `rmcp` client starts the relay program,
//! which talks to the broker over the real local channel.

mod support;

use boxfish_core::model::AgentAccess;
use boxfish_mcp::{Broker, BrokerConfig, Closing, DecisionError, Endpoint, Event};
use rmcp::transport::TokioChildProcess;
use serde_json::json;
use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use support::{Agent, Desk, Lab, asked, closed, drain, requested, within};

fn relay(lab: &Lab) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_boxfish-mcp"));
    // The channel name follows the data folder, so the real window, if the
    // user has one open, is never touched.
    command.arg("mcp").env("BOXFISH_DATA_DIR", lab.data_dir());
    command
}

fn endpoint(lab: &Lab) -> Endpoint {
    Endpoint::for_data_dir(&lab.data_dir()).unwrap()
}

#[test]
fn an_agent_works_through_the_relay() {
    let lab = Lab::new();
    lab.trust();
    lab.add("web", AgentAccess::Allow);
    lab.add("asked", AgentAccess::Ask);
    lab.add("hidden", AgentAccess::None);
    let _server = lab.broker.serve(&endpoint(&lab)).unwrap();
    // The name is taken while the window listens.
    assert!(lab.broker.serve(&endpoint(&lab)).is_err());
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = Agent::over("claude-code", TokioChildProcess::new(relay(&lab)).unwrap()).await;

        let tools = within(agent.peer.list_all_tools()).await.unwrap();
        let mut names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "docker_action", "docker_list", "docker_logs", "list_dir", "list_hosts",
                "list_snippets", "read_file", "read_terminal", "run_command", "run_snippet",
                "server_info", "write_file",
            ]
        );
        for tool in &tools {
            let schema = tool.schema_as_json_value();
            let acts = !tool.name.starts_with("list_") || tool.name == "list_dir";
            let has_reason = schema["properties"].get("reason").is_some();
            assert_eq!(has_reason, acts, "{}", tool.name);
            assert!(tool.description.as_ref().is_some_and(|text| text.is_ascii()));
        }

        // The relay answers the list itself; it goes to the window at the
        // first call, and the window learns the name the agent gave.
        assert!(lab.broker.agents().is_empty());
        let listed = agent.call("list_hosts", json!({})).await.json();
        let connected = drain(&mut events);
        assert!(connected.iter().any(|event| matches!(
            event,
            Event::AgentConnected(agent) if agent.claimed_name == "claude-code"
        )));
        assert_eq!(lab.broker.agents()[0].claimed_version, "1.0");
        let hosts: Vec<&str> = listed["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|host| host["name"].as_str().unwrap())
            .collect();
        assert_eq!(hosts, ["web", "asked"]);

        let reply = agent
            .call(
                "run_command",
                json!({"host": "web", "command": "echo-both", "reason": "check"}),
            )
            .await
            .json();
        assert_eq!(reply["untrusted"]["stdout"], "out");
        assert_eq!(reply["exit_code"], 3);

        // A megabyte in each direction survives the relay intact.
        let body = "строка\n".repeat(80_000);
        let call = agent.start(
            "write_file",
            json!({"host": "asked", "path": "/home/tester/big.txt", "content": body, "reason": "r"}),
        );
        let request = requested(&mut events).await;
        assert_eq!(request.content.as_deref(), Some(body.as_str()));
        lab.broker.approve(request.id).unwrap();
        within(call).await.unwrap().json();
        assert_eq!(lab.file("/home/tester/big.txt").unwrap(), body.as_bytes());
        let reply = agent
            .call(
                "read_file",
                json!({"host": "web", "path": "/home/tester/big.txt", "reason": "r"}),
            )
            .await
            .json();
        assert_eq!(reply["untrusted"]["content"], body.as_str());

        agent.hang_up().await;
        within(async {
            loop {
                if let Some(Event::AgentDisconnected(agent)) = events.recv().await {
                    assert_eq!(agent.claimed_name, "claude-code");
                    return;
                }
            }
        })
        .await;
    });
}

#[test]
fn two_relays_at_once() {
    let lab = Lab::new();
    lab.trust();
    lab.add("web", AgentAccess::Ask);
    let _server = lab.broker.serve(&endpoint(&lab)).unwrap();
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let claude = Agent::over("claude-code", TokioChildProcess::new(relay(&lab)).unwrap()).await;
        let codex = Agent::over("codex", TokioChildProcess::new(relay(&lab)).unwrap()).await;

        let arguments = || json!({"host": "web", "command": "echo-both", "reason": "r"});
        let first = claude.start("run_command", arguments());
        let one = requested(&mut events).await;
        let second = codex.start("run_command", arguments());
        let two = requested(&mut events).await;
        assert_eq!(one.agent.claimed_name, "claude-code");
        assert_eq!(two.agent.claimed_name, "codex");

        lab.broker.approve(two.id).unwrap();
        assert_eq!(within(second).await.unwrap().json()["exit_code"], 3);
        assert!(!first.is_finished());
        lab.broker.deny(one.id).unwrap();
        assert!(within(first).await.unwrap().error().contains("denied"));
        claude.hang_up().await;
        codex.hang_up().await;
    });
}

#[test]
fn a_relay_killed_mid_request_takes_the_request_with_it() {
    let lab = Lab::new();
    lab.trust();
    lab.add("web", AgentAccess::Ask);
    let _server = lab.broker.serve(&endpoint(&lab)).unwrap();
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let mut child = relay(&lab)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let transport = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
        let agent = Agent::over("claude-code", transport).await;

        let call = agent.start(
            "write_file",
            json!({"host": "web", "path": "/home/tester/note.txt", "content": "x", "reason": "r"}),
        );
        let request = requested(&mut events).await;

        // The agent's side dies without a word.
        child.kill().await.unwrap();
        // The broken call and the closed channel are noticed in any order.
        let (id, how) = closed(&mut events).await;
        assert_eq!(id, request.id);
        assert!(matches!(how, Closing::AgentGone | Closing::AgentCancelled));
        assert_eq!(lab.broker.approve(request.id), Err(DecisionError::Gone));
        assert!(lab.broker.pending().is_empty());
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(lab.file("/home/tester/note.txt"), None);
        call.abort();

        // The window is unharmed: the next agent connects and works.
        let next = Agent::over("codex", TokioChildProcess::new(relay(&lab)).unwrap()).await;
        let listed = next.call("list_hosts", json!({})).await.json();
        assert_eq!(listed["hosts"][0]["name"], "web");
        next.hang_up().await;
    });
}

#[test]
fn the_agent_may_start_before_the_window_and_outlive_it() {
    // Nobody serves this lab's channel yet.
    let lab = Lab::new();
    lab.trust();
    lab.add("web", AgentAccess::Allow);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = Agent::over("claude-code", TokioChildProcess::new(relay(&lab)).unwrap()).await;
        // The tools are listed at once, and a call says what is wrong.
        assert_eq!(within(agent.peer.list_all_tools()).await.unwrap().len(), 12);
        for _ in 0..2 {
            let reply = agent.call("list_hosts", json!({})).await;
            assert!(
                reply.error().contains("Boxfish is not running"),
                "{}",
                reply.error()
            );
        }

        // The window opens later: the very next call works, nothing to reconnect.
        let window = lab.broker.serve(&endpoint(&lab)).unwrap();
        let listed = agent.call("list_hosts", json!({})).await.json();
        assert_eq!(listed["hosts"][0]["name"], "web");
        let reply = agent
            .call(
                "run_command",
                json!({"host": "web", "command": "echo-both", "reason": "r"}),
            )
            .await
            .json();
        assert_eq!(reply["exit_code"], 3);
        let seen = drain(&mut events);
        assert!(seen.iter().any(|event| matches!(
            event,
            Event::AgentConnected(agent) if agent.claimed_name == "claude-code"
        )));

        // The window is closed: an error in words, and the relay lives on.
        drop(window);
        within(async {
            while !lab.broker.agents().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        let reply = agent.call("list_hosts", json!({})).await;
        assert!(
            reply.error().contains("Boxfish is not running"),
            "{}",
            reply.error()
        );

        // A new window, with a broker of its own as after a restart.
        let restarted = lab.reopen();
        let _window = restarted.serve(&endpoint(&lab)).unwrap();
        let reply = agent
            .call(
                "run_command",
                json!({"host": "web", "command": "echo-both", "reason": "r"}),
            )
            .await
            .json();
        assert_eq!(reply["untrusted"]["stdout"], "out");
        assert_eq!(restarted.agents()[0].claimed_name, "claude-code");
        agent.hang_up().await;
    });
}

#[test]
fn a_call_cut_by_the_window_closing_fails_and_is_not_sent_again() {
    let lab = Lab::new();
    lab.trust();
    lab.add("open", AgentAccess::Allow);
    lab.add("asked", AgentAccess::Ask);
    let window = lab.broker.serve(&endpoint(&lab)).unwrap();
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = Agent::over("claude-code", TokioChildProcess::new(relay(&lab)).unwrap()).await;

        // One command is running on the server (it sleeps for two minutes),
        // one request waits for the person.
        let running = agent.start(
            "run_command",
            json!({"host": "open", "command": "sleep 120", "reason": "r"}),
        );
        let waiting = agent.start(
            "write_file",
            json!({"host": "asked", "path": "/home/tester/note.txt", "content": "x", "reason": "r"}),
        );
        let request = requested(&mut events).await;
        within(async {
            while lab.server.state.accepted.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!running.is_finished() && !waiting.is_finished());

        drop(window);
        for call in [running, waiting] {
            let reply = within(call).await.unwrap();
            assert!(reply.error().contains("may or may not"), "{}", reply.error());
            assert!(reply.error().contains("Do not simply repeat"));
        }
        assert_eq!(lab.broker.approve(request.id), Err(DecisionError::Gone));

        // The window comes back. Neither call is sent again by the relay.
        let _window = lab.broker.serve(&endpoint(&lab)).unwrap();
        drain(&mut events);
        let listed = agent.call("list_hosts", json!({})).await.json();
        assert_eq!(listed["hosts"].as_array().unwrap().len(), 2);
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(asked(&drain(&mut events)), 0);
        assert!(lab.broker.pending().is_empty());
        assert_eq!(lab.file("/home/tester/note.txt"), None);
        let commands = lab
            .broker
            .journal(100)
            .into_iter()
            .filter(|entry| entry.action == "run_command")
            .count();
        assert_eq!(commands, 1);
        agent.hang_up().await;
    });
}

const WINDOW_DIR: &str = "BOXFISH_TEST_WINDOW_DIR";
const WINDOW_HOST: &str = "BOXFISH_TEST_WINDOW_HOST";

/// Not a test: a window in a process of its own, for the test below. It
/// serves the host given in the environment until it is killed.
#[test]
#[ignore = "helper process of a_window_killed_without_a_word_fails_the_call_once"]
fn window_process() {
    let (Some(dir), Ok(host)) = (std::env::var_os(WINDOW_DIR), std::env::var(WINDOW_HOST)) else {
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let desk = Arc::new(Desk::at(dir.clone()));
    desk.hosts
        .lock()
        .unwrap()
        .push(serde_json::from_str(&host).unwrap());
    let config = BrokerConfig {
        dir: Some(dir.join("data")),
        ..BrokerConfig::default()
    };
    let broker = Broker::new(desk, config);
    let _server = broker
        .serve(&Endpoint::for_data_dir(&dir.join("data")).unwrap())
        .unwrap();
    println!("window-ready");
    std::thread::sleep(Duration::from_secs(600));
}

/// Starts [`window_process`] and waits until it listens.
fn window_in_a_process(lab: &Lab, host: &boxfish_core::model::Host) -> std::process::Child {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["window_process", "--exact", "--ignored", "--nocapture"])
        .env(WINDOW_DIR, lab.dir.path())
        .env(WINDOW_HOST, serde_json::to_string(host).unwrap())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let ready = lines.any(|line| line.is_ok_and(|line| line.contains("window-ready")));
    assert!(ready, "the window process did not start");
    child
}

#[test]
fn a_window_killed_without_a_word_fails_the_call_once() {
    let lab = Lab::new();
    lab.trust();
    let host = lab.host("open", AgentAccess::Allow);
    let mut window = window_in_a_process(&lab, &host);
    lab.run(async {
        let agent = Agent::over("claude-code", TokioChildProcess::new(relay(&lab)).unwrap()).await;
        let listed = agent.call("list_hosts", json!({})).await.json();
        assert_eq!(listed["hosts"].as_array().unwrap().len(), 1);

        // The command sleeps on the server for two minutes.
        let running = agent.start(
            "run_command",
            json!({"host": host.id, "command": "sleep 120", "reason": "r"}),
        );
        within(async {
            while lab.server.state.accepted.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!running.is_finished());
        let started = lab.server.state.accepted.load(Ordering::SeqCst);

        // The process dies at once: no reply, no goodbye, only a dead pipe.
        window.kill().unwrap();
        window.wait().unwrap();
        let reply = within(running).await.unwrap();
        assert!(
            reply.error().contains("may or may not"),
            "{}",
            reply.error()
        );
        assert!(reply.error().contains("Do not simply repeat"));

        // There is no window now, and the relay says so instead of hanging.
        let reply = agent.call("list_hosts", json!({})).await;
        assert!(reply.error().contains("not running"), "{}", reply.error());

        // A new window: the relay finds it, and the cut call is not sent again.
        let mut window = window_in_a_process(&lab, &host);
        let listed = agent.call("list_hosts", json!({})).await.json();
        assert_eq!(listed["hosts"].as_array().unwrap().len(), 1);
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(lab.server.state.accepted.load(Ordering::SeqCst), started);
        agent.hang_up().await;
        window.kill().unwrap();
        window.wait().unwrap();
    });
}

#[test]
fn the_relay_says_which_folder_the_agent_works_in() {
    let lab = Lab::new();
    lab.trust();
    lab.add("web", AgentAccess::Ask);
    let _server = lab.broker.serve(&endpoint(&lab)).unwrap();
    let project = lab.dir.path().join("work").join("shop-api");
    std::fs::create_dir_all(&project).unwrap();
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let mut command = relay(&lab);
        command
            .current_dir(&project)
            .env_remove("CLAUDE_PROJECT_DIR");
        let agent = Agent::over("claude-code", TokioChildProcess::new(command).unwrap()).await;
        let call = agent.start(
            "run_command",
            json!({"host": "web", "command": "echo-both", "reason": "r", "role": " tester "}),
        );
        let request = requested(&mut events).await;
        // The name of the folder and nothing of the path to it.
        assert_eq!(request.project, "shop-api");
        assert_eq!(request.role, "tester");
        lab.broker.deny(request.id).unwrap();
        within(call).await.unwrap().error();
        let line = lab.broker.journal(1).remove(0);
        assert_eq!(
            (line.project.as_str(), line.role.as_str()),
            ("shop-api", "tester")
        );
        agent.hang_up().await;

        // A relay from before this sends nothing about a folder, and works.
        let old = lab.agent("claude-code").await;
        let call = old.start(
            "run_command",
            json!({"host": "web", "command": "echo-both", "reason": "r"}),
        );
        let request = requested(&mut events).await;
        assert_eq!((request.project.as_str(), request.role.as_str()), ("", ""));
        lab.broker.deny(request.id).unwrap();
        within(call).await.unwrap().error();
    });
}
