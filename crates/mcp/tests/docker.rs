//! The access rules of `server_info` and the Docker tools, through real MCP
//! calls against an SSH server inside this process with an invented Docker.

mod support;

use boxfish_core::model::{AgentAccess, Environment};
use boxfish_mcp::{Action, Closing, ConnectAnswer, ConnectAsk, DecisionError, Limits};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::time::Duration;
use support::common::{ServerOptions, TestServer};
use support::{Lab, asked, closed, drain, question, requested, within};

/// A shop with containers, a host of this access and quick settling.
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

fn commands(server: &TestServer) -> Vec<String> {
    server.state.docker.lock().unwrap().commands.clone()
}

/// What ran that is not a look at the list.
fn done(server: &TestServer) -> Vec<String> {
    let mut all = commands(server);
    all.retain(|c| !c.starts_with("docker ps") && !c.starts_with("docker stats"));
    all
}

fn id(server: &TestServer, name: &str) -> String {
    server.state.docker.lock().unwrap().get(name).id.clone()
}

fn host(name: &str) -> Value {
    json!({"host": name, "reason": "why"})
}

fn logs(host: &str, container: &str) -> Value {
    json!({"host": host, "container": container, "reason": "why"})
}

fn act(host: &str, container: &str, action: &str) -> Value {
    json!({"host": host, "container": container, "action": action, "reason": "why"})
}

fn production(lab: &Lab, name: &str) -> boxfish_core::model::Host {
    let host = lab.add(name, AgentAccess::Ask);
    lab.edit(&host.id, |host| {
        host.set_environment(Environment::Production)
    });
    host
}

#[test]
fn facts_and_the_list_never_wait_for_the_person_even_on_production() {
    let lab = lab();
    production(&lab, "prod");
    *lab.server.state.stats.lock().unwrap() =
        "MemTotal: 1000 kB\nMemAvailable: 750 kB\nBOXFISH_DF\n/dev/sda1 100 40 60 40% /\n".into();
    lab.server
        .state
        .docker
        .lock()
        .unwrap()
        .get("shop-web")
        .ports = "0.0.0.0:80->80/tcp".into();
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("probe").await;

        let info = agent.call("server_info", host("prod")).await.json();
        let facts = &info["untrusted"];
        assert_eq!(facts["os"], "Ubuntu 24.04 LTS");
        assert_eq!(facts["kernel"], "Linux 6.8.0");
        assert_eq!(facts["uptime_seconds"], 93784);
        assert_eq!(facts["cpu_cores"], 4);
        assert_eq!(facts["memory"]["total_bytes"], 1_024_000);
        assert_eq!(facts["swap"]["used_bytes"], 102_400);
        assert_eq!(facts["disks"][0]["free_bytes"], 61_440);
        assert_eq!(facts["docker"]["usable"], true);
        assert!(info["notice"].as_str().unwrap().contains("untrusted"));

        let list = agent.call("docker_list", host("prod")).await.json();
        let projects = list["untrusted"]["projects"].as_array().unwrap();
        assert_eq!(projects[0]["project"], "shop");
        assert_eq!(projects[1]["project"], Value::Null);
        let web = projects[0]["containers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "shop-web")
            .unwrap();
        assert_eq!(web["id"].as_str().unwrap().len(), 12);
        assert_eq!(web["ports"], "0.0.0.0:80->80/tcp");
        assert_eq!(web["state"], "running");
        assert_eq!(web["cpu_percent"], 1.0);
        assert_eq!(web["memory_bytes"], 24 * 1024 * 1024);
        assert_eq!(projects[1]["containers"][0]["state"], "exited");
        assert_eq!(projects[1]["containers"][0]["exit_code"], 0);

        assert_eq!(asked(&drain(&mut events)), 0);
        // Only fixed commands: nothing of the agent's reaches the server.
        for command in commands(&lab.server) {
            assert!(
                command.starts_with("docker version")
                    || command.starts_with("docker ps -a")
                    || command.starts_with("docker stats --no-stream"),
                "{command}"
            );
        }
    });
}

#[test]
fn a_system_without_docker_or_facts_gives_nulls_not_errors() {
    use support::common::docker::Mode;
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    lab.run(async {
        let agent = lab.agent("probe").await;
        for (mode, installed, usable) in [
            (Mode::Missing, json!(false), false),
            (Mode::Denied, json!(true), false),
            (Mode::Down, json!(true), false),
        ] {
            lab.server.state.docker.lock().unwrap().mode = mode;
            let info = agent.call("server_info", host("web")).await.json();
            let facts = &info["untrusted"];
            assert_eq!(facts["docker"]["installed"], installed);
            assert_eq!(facts["docker"]["usable"], usable);
            assert_eq!(facts["memory"], Value::Null);
            assert_eq!(facts["disks"], Value::Null);
        }
        // The other tools say what is wrong, and never try sudo.
        for (mode, words) in [
            (Mode::Missing, "not installed"),
            (Mode::Denied, "may not use Docker"),
            (Mode::Down, "does not answer"),
        ] {
            lab.server.state.docker.lock().unwrap().mode = mode;
            let reply = agent.call("docker_list", host("web")).await;
            assert!(reply.error().contains(words), "{}", reply.text);
        }
        assert!(commands(&lab.server).iter().all(|c| !c.contains("sudo")));
    });
}

#[test]
fn facts_and_the_list_are_limited_per_host_and_tool() {
    let lab = lab();
    lab.add("web", AgentAccess::Allow);
    lab.add("other", AgentAccess::Allow);
    lab.run(async {
        let agent = lab.agent("probe").await;
        let second = lab.agent("another").await;
        for _ in 0..6 {
            agent.call("server_info", host("web")).await.json();
        }
        // The limit is the server's, whoever asks.
        let reply = second.call("server_info", host("web")).await;
        assert!(reply.error().contains("too often"), "{}", reply.text);
        assert_eq!(lab.server.state.looks.load(Ordering::SeqCst), 6);
        second.call("server_info", host("other")).await.json();
        second.call("docker_list", host("web")).await.json();
    });
}

#[test]
fn looking_up_containers_is_limited_too() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    lab.run(async {
        let agent = lab.agent("probe").await;
        for _ in 0..20 {
            let reply = agent.call("docker_logs", logs("web", "no-such")).await;
            assert!(reply.error().contains("No container"), "{}", reply.text);
        }
        let reply = agent.call("docker_logs", logs("web", "no-such")).await;
        assert!(reply.error().contains("too often"), "{}", reply.text);
        assert_eq!(commands(&lab.server).len(), 20);
    });
}

#[test]
fn hidden_hosts_and_stop_all_refuse_the_new_tools() {
    let lab = lab();
    let hidden = lab.add("secret-db", AgentAccess::None);
    lab.add("web", AgentAccess::Allow);
    lab.run(async {
        let agent = lab.agent("probe").await;
        type Arguments = fn(&str) -> Value;
        let calls: [(&str, Arguments); 4] = [
            ("server_info", |name| host(name)),
            ("docker_list", |name| host(name)),
            ("docker_logs", |name| logs(name, "shop-api")),
            ("docker_action", |name| act(name, "shop-api", "restart")),
        ];
        for (tool, arguments) in calls {
            let missing = agent.call(tool, arguments("no-such-host")).await;
            for wanted in [hidden.name.as_str(), hidden.id.as_str()] {
                let reply = agent.call(tool, arguments(wanted)).await;
                assert_eq!(
                    reply.error().replace(wanted, "X"),
                    missing.error().replace("no-such-host", "X"),
                    "{tool}"
                );
            }
        }
        lab.broker.stop_all();
        for (tool, arguments) in calls {
            let reply = agent.call(tool, arguments("web")).await;
            assert!(reply.error().contains("stopped"), "{}", reply.text);
        }
        assert!(commands(&lab.server).is_empty());
        assert_eq!(lab.server.state.accepted.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn a_new_connection_still_asks_the_person_about_the_server_key() {
    let lab = Lab::new();
    lab.add("web", AgentAccess::Allow);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("probe").await;
        for (tool, arguments) in [
            ("server_info", host("web")),
            ("docker_logs", logs("web", "shop-api")),
        ] {
            let call = agent.start(tool, arguments);
            let asked = question(&mut events).await;
            assert!(matches!(asked.ask, ConnectAsk::HostKey(_)));
            lab.broker
                .answer_connect(asked.id, ConnectAnswer::TrustHostKey(false));
            assert!(within(call).await.unwrap().failed);
        }
        assert!(commands(&lab.server).is_empty());
    });
}

#[test]
fn a_log_on_an_allowed_host_is_read_at_once_and_exactly() {
    let lab = lab();
    lab.add("web", AgentAccess::Allow);
    let api = id(&lab.server, "shop-worker");
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("probe").await;
        let reply = agent
            .call("docker_logs", logs("web", "shop-worker"))
            .await
            .json();
        assert_eq!(asked(&drain(&mut events)), 0);
        assert_eq!(
            done(&lab.server),
            [format!("docker logs --timestamps --tail 200 {api}")]
        );
        // Errors come on the other output and go back where they were.
        let text = reply["untrusted"]["log"].as_str().unwrap();
        let words: Vec<&str> = text.lines().map(|l| l.split_once(' ').unwrap().1).collect();
        assert_eq!(
            words,
            [
                "worker starting",
                "ERROR cannot connect to redis:6379",
                "exit code 1",
                "worker starting",
                "ERROR cannot connect to redis:6379"
            ]
        );
        assert_eq!(reply["lines"], 5);
        assert_eq!(reply["truncated"], false);

        // By the id in any case; the words stay inside Boxfish.
        let mut call = logs("web", &api.to_uppercase());
        call["tail"] = json!(100_000);
        call["since"] = json!("2026-01-02T00:00:00Z");
        call["contains"] = json!("$(reboot); Redis");
        let reply = agent.call("docker_logs", call.clone()).await.json();
        assert_eq!(reply["untrusted"]["log"], "");
        call["contains"] = json!("ReDiS");
        let reply = agent.call("docker_logs", call).await.json();
        assert_eq!(reply["lines"], 2);
        assert_eq!(
            done(&lab.server)[2],
            format!("docker logs --timestamps --tail 2000 --since 2026-01-02T00:00:00Z {api}")
        );
        assert!(commands(&lab.server).iter().all(|c| !c.contains("reboot")));
        assert!(
            commands(&lab.server)
                .iter()
                .all(|c| !c.contains("--follow"))
        );
    });
}

#[test]
fn since_is_strictly_checked_before_anything_runs() {
    let lab = lab();
    lab.add("web", AgentAccess::Allow);
    lab.run(async {
        let agent = lab.agent("probe").await;
        for wrong in [
            "yesterday",
            "10",
            "10d",
            "1h 30m",
            "10m; reboot",
            "10m\n",
            "$(date)",
            "2026-01-02",
            "2026-01-02T15:04:05",
            "2026-13-02T15:04:05Z",
            "2026-01-02T15:04:05Z x",
            "--follow",
        ] {
            let mut call = logs("web", "shop-api");
            call["since"] = json!(wrong);
            let reply = agent.call("docker_logs", call).await;
            assert!(reply.error().contains("since"), "{wrong}: {}", reply.text);
        }
        assert!(commands(&lab.server).is_empty());
        for right in ["90s", "1h30m", "2026-01-02T15:04:05.5+09:00"] {
            let mut call = logs("web", "shop-api");
            call["since"] = json!(right);
            agent.call("docker_logs", call).await.json();
        }
    });
}

#[test]
fn a_long_log_is_cut_at_the_start_and_says_so() {
    let lab = lab();
    lab.add("web", AgentAccess::Allow);
    {
        let mut docker = lab.server.state.docker.lock().unwrap();
        let line = "x".repeat(3000);
        for n in 0..200 {
            docker.say("shop-api", &format!("{n} {line}"));
        }
    }
    lab.run(async {
        let agent = lab.agent("probe").await;
        let reply = agent
            .call("docker_logs", logs("web", "shop-api"))
            .await
            .json();
        let text = reply["untrusted"]["log"].as_str().unwrap();
        assert_eq!(reply["truncated"], true);
        assert!(text.len() <= 256 * 1024);
        assert!(text.starts_with("2026-"));
        assert!(text.trim_end().lines().last().unwrap().contains(" 199 x"));
    });
}

#[test]
fn a_rule_reads_the_log_of_one_name_and_nothing_else() {
    let lab = lab();
    let web = lab.add("web", AgentAccess::Ask);
    lab.add("other", AgentAccess::Ask);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("probe").await;
        let call = agent.start("docker_logs", logs("web", "shop-api"));
        let request = requested(&mut events).await;
        assert_eq!(request.action, Action::DockerLogs);
        assert!(request.can_allow_always);
        let first = id(&lab.server, "shop-api");
        assert_eq!(
            request.subject,
            format!("docker logs --timestamps --tail 200 {first}")
        );
        assert_eq!(done(&lab.server), Vec::<String>::new());
        let rule = lab.broker.allow_always(request.id).unwrap();
        assert_eq!(
            (rule.action, rule.subject.as_str()),
            (Action::DockerLogs, "shop-api")
        );
        assert_eq!(rule.host_id, web.id);
        within(call).await.unwrap().json();
        assert_eq!(done(&lab.server), std::slice::from_ref(&request.subject));

        // Made anew, it has another id and is still this name; any options.
        {
            let mut docker = lab.server.state.docker.lock().unwrap();
            docker.remove("shop-api");
            docker.add("shop-api", "shop/api:2.5", Some("shop"));
        }
        let mut more = logs("web", "shop-api");
        more["tail"] = json!(7);
        more["since"] = json!("5m");
        more["contains"] = json!("x");
        agent.call("docker_logs", more).await.json();
        assert_eq!(asked(&drain(&mut events)), 0);

        // Another container, host, tool or a command of the same words.
        let other = format!("docker logs --timestamps --tail 200 {first}");
        for (tool, arguments) in [
            ("docker_logs", logs("web", "shop-web")),
            ("docker_logs", logs("other", "shop-api")),
            ("docker_action", act("web", "shop-api", "restart")),
            (
                "run_command",
                json!({"host": "web", "command": other, "reason": "r"}),
            ),
            (
                "run_command",
                json!({"host": "web", "command": "shop-api", "reason": "r"}),
            ),
        ] {
            let call = agent.start(tool, arguments);
            let request = requested(&mut events).await;
            lab.broker.deny(request.id).unwrap();
            assert!(within(call).await.unwrap().error().contains("denied"));
        }

        // Saved, read again after a restart, and removable.
        let again = lab.reopen();
        assert_eq!(again.rules(), std::slice::from_ref(&rule));
        assert!(lab.broker.revoke(&rule.id));
        let call = agent.start("docker_logs", logs("web", "shop-api"));
        let request = requested(&mut events).await;
        lab.broker.deny(request.id).unwrap();
        assert!(within(call).await.unwrap().failed);
    });
}

#[test]
fn rules_saved_before_still_load() {
    let lab = Lab::prepared(ServerOptions::default(), Limits::default(), |_, _| {});
    let rules = r#"{"rules": [{"id": "a", "host_id": "h", "action": "run_command",
        "subject": "uptime", "created": 1}]}"#;
    std::fs::write(lab.data_dir().join("agent-rules.json"), rules).unwrap();
    let again = lab.reopen();
    assert_eq!(again.rules().len(), 1);
    assert_eq!(again.rules()[0].subject, "uptime");
}

#[test]
fn production_has_no_always_for_logs_and_going_production_kills_the_rule() {
    let lab = lab();
    let web = lab.add("web", AgentAccess::Ask);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("probe").await;
        let call = agent.start("docker_logs", logs("web", "shop-api"));
        let request = requested(&mut events).await;
        lab.broker.allow_always(request.id).unwrap();
        within(call).await.unwrap().json();

        lab.edit(&web.id, |host| {
            host.set_environment(Environment::Production)
        });
        let call = agent.start("docker_logs", logs("web", "shop-api"));
        let request = requested(&mut events).await;
        assert!(request.production && !request.can_allow_always);
        assert_eq!(
            lab.broker.allow_always(request.id),
            Err(DecisionError::Production)
        );
        assert!(lab.broker.rules().is_empty());
        // The confirmation of a production host is asked for here too.
        lab.broker.require_person(true);
        assert_eq!(
            lab.broker.approve(request.id),
            Err(DecisionError::Unconfirmed)
        );
        lab.broker.approve_confirmed(request.id).unwrap();
        within(call).await.unwrap().json();
    });
}

#[test]
fn an_action_is_always_asked_and_can_never_be_remembered() {
    let lab = lab();
    lab.add("web", AgentAccess::Allow);
    let worker = id(&lab.server, "shop-worker");
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("probe").await;
        for (action, verb) in [
            (Action::DockerRestart, "restart"),
            (Action::DockerStop, "stop"),
            (Action::DockerStart, "start"),
        ] {
            let before = done(&lab.server).len();
            let call = agent.start("docker_action", act("web", "shop-worker", verb));
            let request = requested(&mut events).await;
            assert_eq!(request.action, action);
            assert_eq!(request.subject, format!("docker {verb} {worker}"));
            assert!(!request.can_allow_always);
            assert_eq!(
                lab.broker.allow_always(request.id),
                Err(DecisionError::EveryTime)
            );
            assert_eq!(done(&lab.server).len(), before);
            lab.broker.approve(request.id).unwrap();
            let reply = within(call).await.unwrap().json();
            assert_eq!(done(&lab.server)[before], request.subject);
            let now = &reply["untrusted"];
            let state = if verb == "stop" { "exited" } else { "running" };
            assert_eq!(now["state"], state);
            assert_eq!(reply["settled"], true);
            assert!(now["log"].as_str().unwrap().contains("redis"));
            assert_eq!(
                done(&lab.server)[before + 1],
                format!("docker logs --timestamps --tail 20 {worker}")
            );
        }
        assert!(lab.broker.rules().is_empty());

        // A rule written into the file by hand allows nothing and is dropped.
        let rule = json!({"rules": [{"id": "a", "host_id": "web", "action": "docker_restart",
            "subject": format!("docker restart {worker}"), "created": 1}]});
        std::fs::write(lab.data_dir().join("agent-rules.json"), rule.to_string()).unwrap();
        assert!(lab.reopen().rules().is_empty());

        // Refused, nothing runs.
        let before = done(&lab.server).len();
        let call = agent.start("docker_action", act("web", "shop-worker", "stop"));
        let request = requested(&mut events).await;
        lab.broker.deny(request.id).unwrap();
        assert!(within(call).await.unwrap().error().contains("denied"));
        assert_eq!(done(&lab.server).len(), before);
    });
}

#[test]
fn a_container_that_falls_again_is_reported_as_it_is() {
    let lab = lab();
    lab.add("web", AgentAccess::Allow);
    lab.server.state.docker.lock().unwrap().falls_after = Some(2);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("probe").await;
        let call = agent.start("docker_action", act("web", "shop-api", "restart"));
        let request = requested(&mut events).await;
        lab.broker.approve(request.id).unwrap();
        let reply = within(call).await.unwrap().json();
        assert_eq!(reply["untrusted"]["state"], "restarting");
        assert_eq!(reply["untrusted"]["exit_code"], 137);
        assert_eq!(reply["settled"], false);
    });
}

#[test]
fn a_container_that_went_is_never_replaced_by_another_of_its_name() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    let old = id(&lab.server, "shop-api");
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("probe").await;
        for tool in ["docker_action", "docker_logs"] {
            let arguments = match tool {
                "docker_logs" => logs("web", "shop-api"),
                _ => act("web", "shop-api", "restart"),
            };
            let call = agent.start(tool, arguments);
            let request = requested(&mut events).await;
            let new = {
                let mut docker = lab.server.state.docker.lock().unwrap();
                docker.remove("shop-api");
                docker.add("shop-api", "shop/api:2.5", None).id.clone()
            };
            lab.broker.approve(request.id).unwrap();
            let reply = within(call).await.unwrap();
            assert!(reply.error().contains("gone"), "{}", reply.text);
            assert!(done(&lab.server).iter().all(|c| !c.contains(&new)));
        }
        assert!(done(&lab.server)[0].ends_with(&old));
    });
}

#[test]
fn a_name_that_fits_nothing_or_several_asks_nobody() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("probe").await;
        let reply = agent
            .call("docker_action", act("web", "shop-ap", "stop"))
            .await;
        assert!(reply.error().contains("shop-api"), "{}", reply.text);
        // Every made-up id begins with zeros.
        let reply = agent.call("docker_logs", logs("web", "00000000")).await;
        assert!(reply.error().contains("fits several"), "{}", reply.text);
        let reply = agent
            .call("docker_action", act("web", "shop-api", "rm"))
            .await;
        assert!(reply.error().contains("start, stop or restart"));
        assert_eq!(asked(&drain(&mut events)), 0);
        assert!(done(&lab.server).is_empty());
    });
}

#[test]
fn stop_all_and_a_host_edit_withdraw_a_waiting_action() {
    let lab = lab();
    let web = lab.add("web", AgentAccess::Ask);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("probe").await;

        let call = agent.start("docker_action", act("web", "shop-api", "stop"));
        let request = requested(&mut events).await;
        lab.edit(&web.id, |host| host.address = "localhost".into());
        lab.broker.hosts_changed();
        assert_eq!(
            closed(&mut events).await,
            (request.id, Closing::HostChanged)
        );
        assert!(within(call).await.unwrap().failed);
        lab.edit(&web.id, |host| host.address = "127.0.0.1".into());

        let call = agent.start("docker_action", act("web", "shop-api", "stop"));
        let request = requested(&mut events).await;
        lab.broker.stop_all();
        assert_eq!(closed(&mut events).await, (request.id, Closing::Stopped));
        assert!(within(call).await.unwrap().error().contains("stopped"));
        assert!(done(&lab.server).is_empty());
    });
}

#[test]
fn run_command_is_as_it_was() {
    let lab = lab();
    lab.add("web", AgentAccess::Allow);
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("probe").await;
        let call = json!({"host": "web", "command": "docker version --format x", "reason": "r"});
        agent.call("run_command", call).await.json();
        assert_eq!(asked(&drain(&mut events)), 0);
    });
}
