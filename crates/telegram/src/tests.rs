//! A real broker, real MCP agents, an SSH server inside the process and a
//! stand-in for the Bot API on 127.0.0.1. Nothing leaves this computer and
//! nothing is kept in the system's store.

#[path = "../../mcp/tests/support/mod.rs"]
mod support;

mod fake;

use crate::{Config, Key, OnPhone, Problem, Stage, Status, Telegram, Timing, Vault};
use boxfish_core::model::{AgentAccess, Environment, Host};
use boxfish_mcp::{Broker, DecisionError, Limits, Outcome, Request};
use fake::{Fake, Message};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::common::{CODE, Interactive, ServerOptions, USER, store::Mood};
use support::{Agent, Lab, asked, drain, question, requested, within};

const TOKEN: &str = "424242:AAinventedTokenForTestsOnly_0123456";
const PERSON: i64 = 777;
const UNIT: Duration = Duration::from_millis(25);

#[derive(Default)]
struct Memory {
    text: Mutex<Option<String>>,
    broken: AtomicBool,
    /// The system asks the person: every call waits until they answer.
    silent: AtomicBool,
    /// They said no.
    refuses: AtomicBool,
}

impl Memory {
    fn ask(&self) -> Result<(), ()> {
        while self.silent.load(SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        match self.refuses.load(SeqCst) {
            true => Err(()),
            false => Ok(()),
        }
    }
}

impl Vault for Memory {
    fn load(&self) -> Result<Option<String>, ()> {
        self.ask()?;
        Ok(self.text.lock().unwrap().clone())
    }

    fn save(&self, text: &str) -> Result<(), ()> {
        self.ask()?;
        if self.broken.load(SeqCst) {
            return Err(());
        }
        *self.text.lock().unwrap() = Some(text.into());
        Ok(())
    }

    fn delete(&self) -> Result<(), ()> {
        self.ask()?;
        *self.text.lock().unwrap() = None;
        Ok(())
    }
}

/// The window's Telegram, its bot server and what the person does with it.
struct Phone {
    telegram: Telegram,
    fake: Fake,
    vault: Arc<Memory>,
    away: Arc<AtomicBool>,
}

fn config(fake: &Fake, vault: &Arc<Memory>, away: &Arc<AtomicBool>, code: Duration) -> Config {
    let away = away.clone();
    Config {
        vault: vault.clone(),
        away: Arc::new(move || away.load(SeqCst)),
        timing: Timing {
            tick: Duration::from_millis(20),
            retry: UNIT,
            code,
            store: Duration::from_millis(100),
        },
        computer: "test-computer".into(),
        server: crate::api::Server::telegram(),
    }
    .local(fake.port)
}

fn start(broker: &Broker, fake: Fake, vault: Arc<Memory>, code: Duration) -> Phone {
    let away = Arc::new(AtomicBool::new(true));
    let telegram = Telegram::start(broker, config(&fake, &vault, &away, code)).unwrap();
    Phone {
        telegram,
        fake,
        vault,
        away,
    }
}

fn fresh(broker: &Broker) -> Phone {
    start(
        broker,
        Fake::start(TOKEN),
        Arc::default(),
        Duration::from_secs(60),
    )
}

async fn until<T>(mut look: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "timed out");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Long enough for anything that was going to happen.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(250)).await;
}

impl Phone {
    fn status(&self) -> Status {
        self.telegram.status().borrow().clone()
    }

    async fn wait(&self, want: impl Fn(&Status) -> bool) -> Status {
        until(|| Some(self.status()).filter(|status| want(status))).await
    }

    /// Sends the token and gives back the code on the screen.
    async fn begin(&self) -> String {
        self.telegram.setup(TOKEN.into(), "desk".into());
        let status = self
            .wait(|status| matches!(status.stage, Stage::Code { .. }))
            .await;
        match status.stage {
            Stage::Code { code, .. } => code,
            _ => unreachable!(),
        }
    }

    async fn pair(&self) {
        let code = self.begin().await;
        self.fake.say(PERSON, PERSON, "private", &code);
        self.wait(|status| matches!(status.stage, Stage::Connected { .. }))
            .await;
        // The greeting.
        until(|| self.fake.messages().first().cloned()).await;
    }

    /// The newest message about a request or a question.
    async fn message(&self, want: impl Fn(&Message) -> bool) -> Message {
        until(|| self.fake.messages().into_iter().rev().find(|m| want(m))).await
    }

    async fn saying(&self, words: &str) -> Message {
        self.message(|message| message.text.contains(words)).await
    }

    async fn request_message(&self) -> Message {
        self.message(|message| !message.buttons.is_empty()).await
    }

    /// The message with buttons that came after `last`: an older one may not
    /// have been edited yet.
    async fn request_after(&self, last: usize) -> Message {
        self.message(|message| message.id > last as i64 && !message.buttons.is_empty())
            .await
    }

    fn press(&self, message: &Message, label: &str) {
        self.fake.press(
            PERSON,
            PERSON,
            "private",
            message.id,
            &message.button(label),
        );
    }
}

fn lab() -> Lab {
    let lab = Lab::new();
    lab.trust();
    lab
}

fn production(lab: &Lab, name: &str) -> Host {
    let mut host = lab.host(name, AgentAccess::Ask);
    host.environment = Environment::Production;
    lab.desk.hosts.lock().unwrap().push(host.clone());
    host
}

fn command(host: &str, command: &str) -> Value {
    json!({"host": host, "command": command, "reason": "check the disk", "role": "orchestrator"})
}

fn executed(lab: &Lab) -> usize {
    lab.server.state.execs.load(SeqCst)
}

/// Starts a command on a host that asks, and waits for both ends to see it.
async fn asked_command(
    lab: &Lab,
    phone: &Phone,
    agent: &Agent,
    host: &str,
    text: &str,
) -> (tokio::task::JoinHandle<support::Reply>, Request, Message) {
    let mut events = lab.broker.subscribe();
    let last = phone.fake.messages().len();
    let call = agent.start("run_command", command(host, text));
    let request = requested(&mut events).await;
    let message = phone.request_after(last).await;
    (call, request, message)
}

#[test]
fn pairing_needs_the_code_from_a_private_chat() {
    let lab = lab();
    let phone = fresh(&lab.broker);
    // Written before Boxfish asked for anything: it pairs nobody.
    phone.fake.say(999, 999, "private", "000000");
    lab.run(async {
        let code = phone.begin().await;
        assert_eq!(code.len(), 6);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));
        // None of these is a try.
        phone.fake.say(5, -100, "group", &code);
        phone.fake.say(5, 6, "private", &code);
        phone.fake.say(PERSON, PERSON, "private", "/start");
        phone.fake.say(PERSON, PERSON, "private", "hello");
        settle().await;
        assert!(matches!(phone.status().stage, Stage::Code { .. }));
        assert_eq!(phone.vault.load(), Ok(None));
        // Spaces are how the code is shown.
        let spaced = format!("{} {}", &code[..3], &code[3..]);
        phone.fake.say(PERSON, PERSON, "private", &spaced);
        let status = phone
            .wait(|status| matches!(status.stage, Stage::Connected { .. }))
            .await;
        assert_eq!(
            status.stage,
            Stage::Connected {
                bot: "test_boxfish_bot".into(),
                computer: "desk".into(),
                send: true,
                away_only: true,
            }
        );
        // The token and the person are in the store, the token nowhere else.
        let kept = phone.vault.load().unwrap().unwrap();
        assert!(kept.contains(TOKEN) && kept.contains("777"));
        assert!(!format!("{status:?}").contains("invented"));
        for entry in std::fs::read_dir(lab.data_dir()).unwrap() {
            let text = std::fs::read(entry.unwrap().path()).unwrap();
            assert!(!String::from_utf8_lossy(&text).contains("invented"));
        }
    });
}

#[test]
fn a_code_takes_few_tries_and_little_time() {
    let lab = lab();
    let phone = start(
        &lab.broker,
        Fake::start(TOKEN),
        Arc::default(),
        Duration::from_millis(1500),
    );
    lab.run(async {
        let code = phone.begin().await;
        let wrong = if code == "000000" { "111111" } else { "000000" };
        for _ in 0..4 {
            phone.fake.say(PERSON, PERSON, "private", wrong);
        }
        settle().await;
        assert!(matches!(phone.status().stage, Stage::Code { .. }));
        phone.fake.say(PERSON, PERSON, "private", wrong);
        let status = phone.wait(|status| status.stage == Stage::Off).await;
        assert_eq!(status.problem, Some(Problem::TooManyTries));
        // The right one is too late now.
        phone.fake.say(PERSON, PERSON, "private", &code);
        settle().await;
        assert_eq!(phone.vault.load(), Ok(None));

        let code = phone.begin().await;
        let status = phone.wait(|status| status.stage == Stage::Off).await;
        assert_eq!(status.problem, Some(Problem::CodeExpired));
        phone.fake.say(PERSON, PERSON, "private", &code);
        settle().await;
        assert_eq!(phone.vault.load(), Ok(None));
    });
}

#[test]
fn a_bad_token_and_a_broken_store_are_said() {
    let lab = lab();
    let phone = fresh(&lab.broker);
    lab.run(async {
        for token in [
            "",
            "not a token",
            "1:short",
            "1/../x:AAAAAAAAAAAAAAAAAAAAAAAA",
        ] {
            phone.telegram.setup(token.into(), String::new());
            phone
                .wait(|status| status.problem == Some(Problem::TokenShape))
                .await;
        }
        assert_eq!(phone.fake.count(""), 0);
        phone
            .telegram
            .setup("1:AAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(), String::new());
        phone
            .wait(|status| status.problem == Some(Problem::BadToken))
            .await;
        phone.vault.broken.store(true, SeqCst);
        let code = phone.begin().await;
        phone.fake.say(PERSON, PERSON, "private", &code);
        phone
            .wait(|status| status.problem == Some(Problem::Vault) && status.stage == Stage::Off)
            .await;
    });
}

#[test]
fn one_tap_allows_on_an_ordinary_host() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let agent = lab.agent("claude-code").await;
        let (call, _, message) = asked_command(&lab, &phone, &agent, "web", "echo-both").await;
        for words in [
            "Агент просит выполнить команду",
            "claude-code",
            "desk",
            "Роль: orchestrator",
            "Проект: не указан",
            "Сервер: web",
            "Зачем: check the disk",
            "echo-both",
            "Ждёт ответа до ",
        ] {
            assert!(message.text.contains(words), "{words}: {}", message.text);
        }
        assert_eq!(message.labels(), ["✅ Разрешить", "❌ Отклонить"]);
        assert_eq!(executed(&lab), 0);

        phone.press(&message, "Разрешить");
        let reply = within(call).await.unwrap().json();
        assert_eq!(reply["exit_code"], 3);
        let done = phone.saying("код выхода 3").await;
        assert_eq!(done.id, message.id);
        assert!(done.text.contains("Разрешено с телефона в "));
        assert!(done.buttons.is_empty());
        let line = lab.broker.journal(1).remove(0);
        assert!(line.phone);
        assert_eq!(line.detail, "разрешено с телефона");
        assert_eq!(line.role, "orchestrator");

        // Never the output, the address of the host or the name of its user.
        for sent in phone.fake.sent_texts() {
            assert!(
                !sent.contains("127.0.0.1") && !sent.contains(USER),
                "{sent}"
            );
            assert!(!sent.contains("\nout\n") && !sent.contains("err"), "{sent}");
        }
    });
}

#[test]
fn a_tap_rejects_and_the_journal_says_where_from() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let agent = lab.agent("codex").await;
        let (call, request, message) =
            asked_command(&lab, &phone, &agent, "web", "echo-both").await;
        phone.press(&message, "Отклонить");
        assert!(within(call).await.unwrap().error().contains("denied"));
        let done = phone.saying("Отклонено с телефона").await;
        assert!(done.buttons.is_empty());
        assert_eq!(executed(&lab), 0);
        assert_eq!(lab.broker.approve(request.id), Err(DecisionError::Gone));
        let line = lab.broker.journal(1).remove(0);
        assert!(line.phone);
        assert_eq!(line.outcome, Outcome::Denied);
        assert_eq!(line.detail, "отклонено с телефона");
    });
}

#[test]
fn production_takes_two_taps() {
    let lab = lab();
    production(&lab, "shop-prod");
    // As on a Mac that confirms the person: the computer's click is not
    // enough, two taps of the phone are.
    lab.broker.require_person(true);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let agent = lab.agent("claude-code").await;
        let (call, request, first) =
            asked_command(&lab, &phone, &agent, "shop-prod", "echo-both").await;
        assert!(first.text.contains("shop-prod 🔴 боевой"));
        assert_eq!(first.labels(), ["✅ Разрешить", "❌ Отклонить"]);
        assert_eq!(
            lab.broker.approve(request.id),
            Err(DecisionError::Unconfirmed)
        );

        phone.press(&first, "Разрешить");
        let asking = phone.saying("Это боевой сервер. Выполнить команду?").await;
        assert_eq!(asking.id, first.id);
        assert_eq!(asking.labels(), ["Да, выполнить", "Назад"]);
        settle().await;
        assert_eq!(executed(&lab), 0);

        // The first button is used up.
        phone.press(&first, "Разрешить");
        settle().await;
        assert!(!call.is_finished());

        phone.press(&asking, "Назад");
        let back = phone
            .message(|m| m.labels() == ["✅ Разрешить", "❌ Отклонить"])
            .await;
        // The button of the question went away with it.
        phone.press(&asking, "Да, выполнить");
        settle().await;
        assert_eq!(executed(&lab), 0);

        phone.press(&back, "Разрешить");
        let asking = phone
            .message(|m| m.labels().contains(&"Назад".into()))
            .await;
        phone.press(&asking, "Да, выполнить");
        assert_eq!(within(call).await.unwrap().json()["exit_code"], 3);
        phone.saying("Разрешено с телефона").await;
        assert!(lab.broker.journal(1)[0].phone);
    });
}

#[test]
fn the_desk_is_the_only_way_and_it_keeps_its_own_rules() {
    let lab = lab();
    production(&lab, "shop-prod");
    lab.add("web", AgentAccess::Ask);
    let desk = lab.broker.phone_desk().unwrap();
    assert!(lab.broker.phone_desk().is_none());
    lab.run(async {
        let mut events = lab.broker.subscribe();
        let agent = lab.agent("claude-code").await;
        let call = agent.start("run_command", command("shop-prod", "echo-both"));
        let request = requested(&mut events).await;
        assert_eq!(desk.approve(request.id), Err(DecisionError::Unconfirmed));
        desk.first_tap(request.id).unwrap();
        desk.step_back(request.id).unwrap();
        assert_eq!(desk.approve(request.id), Err(DecisionError::Unconfirmed));
        desk.deny(request.id).unwrap();
        within(call).await.unwrap().error();

        let write = json!({"host": "web", "path": "/home/tester/x", "content": "y", "reason": "r"});
        let call = agent.start("write_file", write);
        let request = requested(&mut events).await;
        assert_eq!(desk.approve(request.id), Err(DecisionError::ComputerOnly));
        assert_eq!(desk.first_tap(request.id), Err(DecisionError::ComputerOnly));
        let call2 = agent.start("run_command", command("web", "a\u{202e}b"));
        let hidden = requested(&mut events).await;
        assert_eq!(desk.approve(hidden.id), Err(DecisionError::ComputerOnly));
        // Both still wait for the computer.
        lab.broker.approve(request.id).unwrap();
        lab.broker.deny(hidden.id).unwrap();
        within(call).await.unwrap().json();
        within(call2).await.unwrap().error();
    });
}

#[test]
fn a_temporary_permission_is_a_matter_of_the_computer() {
    let lab = lab();
    production(&lab, "shop-prod");
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let agent = lab.agent("claude-code").await;
        let (call, request, message) =
            asked_command(&lab, &phone, &agent, "shop-prod", "echo-both").await;
        // The phone has no button for it.
        assert_eq!(message.labels(), ["✅ Разрешить", "❌ Отклонить"]);
        lab.broker
            .approve_for(request.id, Duration::from_secs(15 * 60))
            .unwrap();
        within(call).await.unwrap().json();
        let done = phone.saying("Разрешено на время на компьютере в ").await;
        assert_eq!(done.id, message.id);
        assert!(done.buttons.is_empty());

        // What runs by it is no news for the phone.
        let sent = phone.fake.count("sendMessage");
        for _ in 0..3 {
            let call = agent.start("run_command", command("shop-prod", "echo-both"));
            within(call).await.unwrap().json();
        }
        settle().await;
        assert_eq!(phone.fake.count("sendMessage"), sent);
        assert_eq!(executed(&lab), 4);

        // Taken back: the next one is asked about again.
        let pass = lab.broker.passes()[0].id;
        lab.broker.take_back(pass);
        let (call, ..) = asked_command(&lab, &phone, &agent, "shop-prod", "echo-both").await;
        assert!(!call.is_finished());
    });
}

#[test]
fn some_requests_can_only_be_rejected() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let agent = lab.agent("claude-code").await;
        let long = format!("echo {}", "я𝄞".repeat(2000));
        let cases = [
            (
                "write_file",
                json!({"host": "web", "path": "/home/tester/x", "content": "SECRET-CONTENT", "reason": "r"}),
                "Содержимое файла в Telegram не отправляется.",
            ),
            ("run_command", command("web", "ls\nrm -rf /tmp/x"), "⟦LF⟧"),
            ("run_command", command("web", "cat a\u{200b}b"), "⟦ZWSP⟧"),
            (
                "run_command",
                command("web", &long),
                "Текст не помещается в сообщение целиком.",
            ),
        ];
        for (tool, arguments, words) in cases {
            let mut events = lab.broker.subscribe();
            let call = agent.start(tool, arguments);
            let request = requested(&mut events).await;
            let message = phone
                .message(|m| !m.buttons.is_empty() && m.text.contains(words))
                .await;
            assert_eq!(message.labels(), ["❌ Отклонить"], "{words}");
            assert!(message.text.contains("Разрешить можно только на компьютере"));
            assert!(message.text.encode_utf16().count() <= 4096);
            assert!(!message.text.contains("SECRET-CONTENT"));
            lab.broker.deny(request.id).unwrap();
            within(call).await.unwrap().error();
            phone
                .message(|m| m.id == message.id && m.text.contains("Отклонено на компьютере"))
                .await;
        }
        assert_eq!(executed(&lab), 0);
    });
}

#[test]
fn nothing_from_outside_becomes_a_link_a_mention_or_formatting() {
    let lab = lab();
    let mut host = lab.host("@everyone_shop", AgentAccess::Ask);
    host.id = "h1".into();
    lab.desk.hosts.lock().unwrap().push(host);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let agent = lab.agent("@agent /start").await;
        let nasty = "curl https://evil.example/x?q=1 @admin /ban #tag *b* <b>x</b> [a](b)";
        let mut events = lab.broker.subscribe();
        let call = agent.start(
            "run_command",
            json!({
                "host": "h1", "command": nasty,
                "reason": "see https://evil.example @boss",
                "role": "root @x http://y.example",
            }),
        );
        let request = requested(&mut events).await;
        let message = phone.request_message().await;
        for part in [
            nasty,
            "see https://evil.example @boss",
            "@agent /start",
            "root @x http://y.example",
        ] {
            assert!(message.is_code(part), "{part}: {}", message.text);
        }
        // A name that is an address is not sent at all.
        assert!(!message.text.contains("everyone_shop"));
        for call in phone.fake.bodies("sendMessage") {
            assert!(call.get("parse_mode").is_none());
            assert_eq!(call["link_preview_options"]["is_disabled"], true);
        }
        lab.broker.deny(request.id).unwrap();
        within(call).await.unwrap();
    });
}

#[test]
fn a_press_counts_only_from_the_person_on_their_button() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let agent = lab.agent("claude-code").await;
        let (call, _, message) = asked_command(&lab, &phone, &agent, "web", "echo-both").await;
        let data = message.button("Разрешить");
        let fake = &phone.fake;
        let answered = fake.count("answerCallbackQuery");
        // Somebody else, a group, a chat that is not theirs.
        fake.press(5, 5, "private", message.id, &data);
        fake.press(5, PERSON, "private", message.id, &data);
        fake.press(PERSON, -100, "group", message.id, &data);
        fake.press(PERSON, PERSON, "supergroup", message.id, &data);
        settle().await;
        assert_eq!(fake.count("answerCallbackQuery"), answered, "silently");
        // The person, but another message or a value Boxfish never made.
        fake.press(PERSON, PERSON, "private", message.id + 50, &data);
        fake.press(PERSON, PERSON, "private", message.id, "0123456789abcdef");
        settle().await;
        assert!(!call.is_finished());
        assert_eq!(executed(&lab), 0);
        assert_eq!(lab.broker.pending().len(), 1);
        // The real one still works, once.
        phone.press(&message, "Разрешить");
        within(call).await.unwrap().json();
        phone.press(&message, "Разрешить");
        phone.press(&message, "Отклонить");
        settle().await;
        assert_eq!(executed(&lab), 1);
    });
}

#[test]
fn the_first_answer_wins() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let agent = lab.agent("claude-code").await;
        // The computer first.
        let (call, request, message) =
            asked_command(&lab, &phone, &agent, "web", "echo-both").await;
        lab.broker.approve(request.id).unwrap();
        phone.press(&message, "Отклонить");
        within(call).await.unwrap().json();
        let done = phone.saying("Разрешено на компьютере в ").await;
        assert!(!done.text.contains("Отклонено"));
        assert!(!lab.broker.journal(1)[0].phone);

        // The phone first.
        let mut events = lab.broker.subscribe();
        let call = agent.start("run_command", command("web", "echo-both"));
        let request = requested(&mut events).await;
        let message = phone.request_message().await;
        phone.press(&message, "Отклонить");
        within(call).await.unwrap().error();
        assert_eq!(lab.broker.approve(request.id), Err(DecisionError::Gone));
        assert_eq!(executed(&lab), 1);
        // Its buttons go a moment later: the next request must not find them.
        phone.saying("Отклонено с телефона").await;

        // Both at once, again and again: one of them, never both.
        for _ in 0..6 {
            let mut events = lab.broker.subscribe();
            let before = executed(&lab);
            let call = agent.start("run_command", command("web", "echo-both"));
            let request = requested(&mut events).await;
            let message = phone.request_message().await;
            phone.press(&message, "Разрешить");
            tokio::time::sleep(Duration::from_millis(20)).await;
            let denied = lab.broker.deny(request.id).is_ok();
            let reply = within(call).await.unwrap();
            assert_eq!(reply.failed, denied);
            assert_eq!(executed(&lab) - before, usize::from(!denied));
            phone
                .message(|m| {
                    m.id == message.id
                        && m.buttons.is_empty()
                        && m.text.contains(if denied {
                            "Отклонено на компьютере"
                        } else {
                            "с телефона"
                        })
                })
                .await;
        }
    });
}

#[test]
fn a_phone_cannot_allow_what_changed_meanwhile() {
    let lab = lab();
    let web = lab.add("web", AgentAccess::Ask);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let agent = lab.agent("claude-code").await;
        type Change = fn(&mut Host);
        let cases: [(Change, &str); 3] = [
            (|host| host.user = "someone".into(), "хост изменился"),
            (
                |host| host.environment = Environment::Production,
                "хост изменился",
            ),
            (
                |host| host.set_agent_access(AgentAccess::None),
                "скрыт от агентов",
            ),
        ];
        for (change, words) in cases {
            let (call, _, message) = asked_command(&lab, &phone, &agent, "web", "echo-both").await;
            // Not told to the broker: the press itself must look.
            lab.edit(&web.id, change);
            phone.press(&message, "Разрешить");
            within(call).await.unwrap().error();
            phone
                .message(|m| m.id == message.id && m.text.contains(words))
                .await;
            lab.edit(&web.id, |host| *host = web.clone());
        }
        // Stopped.
        let (call, _, message) = asked_command(&lab, &phone, &agent, "web", "echo-both").await;
        lab.broker.stop_all();
        phone.press(&message, "Разрешить");
        within(call).await.unwrap().error();
        phone.saying("Остановлено кнопкой «Остановить всё»").await;
        lab.broker.resume();
        // Withdrawn.
        let (call, _, message) = asked_command(&lab, &phone, &agent, "web", "echo-both").await;
        agent.hang_up().await;
        call.abort();
        // Leaving withdraws the call and closes the line: either is told first.
        phone
            .message(|m| {
                m.id == message.id
                    && (m.text.contains("Агент отключился") || m.text.contains("Агент отозвал"))
            })
            .await;
        phone.press(&message, "Разрешить");
        settle().await;
        assert_eq!(executed(&lab), 0);
    });
}

#[test]
fn a_delivered_request_waits_longer_only_for_an_agent_that_does() {
    let limits = Limits {
        request_ttl: Duration::from_millis(1500),
        phone_ttl: Duration::from_secs(5),
        ..Limits::default()
    };
    let lab = Lab::with(ServerOptions::default(), limits);
    lab.trust();
    lab.add("web", AgentAccess::Ask);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let claude = lab.agent("claude-code").await;
        let (call, _, message) = asked_command(&lab, &phone, &claude, "web", "echo-both").await;
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(!call.is_finished(), "gave up although the phone has it");
        phone.press(&message, "Разрешить");
        within(call).await.unwrap().json();

        // Codex gives a call up after five minutes: no longer for it.
        let codex = lab.agent("codex-mcp-client").await;
        let started = Instant::now();
        let (call, _, message) = asked_command(&lab, &phone, &codex, "web", "echo-both").await;
        within(call).await.unwrap().error();
        assert!(started.elapsed() < Duration::from_secs(4));
        let gone = phone
            .message(|m| m.id == message.id && m.text.contains("Срок ожидания истёк"))
            .await;
        assert!(gone.buttons.is_empty());

        // Not delivered: the usual wait, whoever asks.
        phone.fake.down(true);
        let started = Instant::now();
        let reply = claude
            .call("run_command", command("web", "echo-both"))
            .await;
        assert!(reply.failed);
        assert!(started.elapsed() < Duration::from_secs(4));
    });
}

#[test]
fn nothing_is_sent_while_the_person_is_at_the_computer() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        phone.away.store(false, SeqCst);
        let agent = lab.agent("claude-code").await;
        let mut events = lab.broker.subscribe();
        let call = agent.start("run_command", command("web", "echo-both"));
        let request = requested(&mut events).await;
        settle().await;
        assert_eq!(phone.fake.count("sendMessage"), 1, "only the greeting");
        // Answered before the person left: never sent.
        lab.broker.deny(request.id).unwrap();
        within(call).await.unwrap();
        phone.away.store(true, SeqCst);
        settle().await;
        assert_eq!(phone.fake.count("sendMessage"), 1);

        // Leaving while one waits sends it.
        phone.away.store(false, SeqCst);
        let call = agent.start("run_command", command("web", "echo-both"));
        requested(&mut events).await;
        settle().await;
        assert_eq!(phone.fake.count("sendMessage"), 1);
        phone.away.store(true, SeqCst);
        let message = phone.request_message().await;

        // Switching sending off takes the buttons back and stops listening.
        phone.telegram.set_send(false);
        phone
            .message(|m| m.id == message.id && m.buttons.is_empty() && m.text.contains("выключена"))
            .await;
        settle().await;
        let polls = phone.fake.count("getUpdates");
        settle().await;
        assert_eq!(phone.fake.count("getUpdates"), polls);
        assert_eq!(lab.broker.pending().len(), 1);
        phone.press(&message, "Разрешить");
        settle().await;
        assert!(!call.is_finished());

        // On again, and whether the person is there no longer matters.
        phone.away.store(false, SeqCst);
        phone.telegram.set_away_only(false);
        phone.telegram.set_send(true);
        let again = phone
            .message(|m| m.id != message.id && !m.buttons.is_empty())
            .await;
        // The press made while off is thrown away, not saved up.
        settle().await;
        assert!(!call.is_finished());
        phone.press(&again, "Разрешить");
        within(call).await.unwrap().json();
    });
}

#[test]
fn the_window_is_told_what_is_on_the_phone_and_what_will_be() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    let phone = fresh(&lab.broker);
    lab.run(async {
        let agent = lab.agent("claude-code").await;
        let mut events = lab.broker.subscribe();
        phone.away.store(false, SeqCst);
        let call = agent.start("run_command", command("web", "echo-both"));
        let request = requested(&mut events).await;
        let key = Key::Request(request.id);
        let about = |status: &Status| status.waiting.get(&key).copied();
        settle().await;
        assert_eq!(about(&phone.status()), None, "not connected");

        phone.pair().await;
        phone.wait(|s| about(s) == Some(OnPhone::Later)).await;

        // Without the wait for the person to leave, nothing is for later.
        phone
            .fake
            .fail_always("sendMessage", 403, json!({"ok": false, "error_code": 403}));
        phone.telegram.set_away_only(false);
        let status = phone.wait(|s| s.problem == Some(Problem::Blocked)).await;
        assert_eq!(about(&status), None);
        // Nor is anything promised while Telegram refuses.
        phone.telegram.set_away_only(true);
        settle().await;
        assert_eq!(about(&phone.status()), None);

        phone.fake.heal();
        phone.away.store(true, SeqCst);
        phone.wait(|s| about(s) == Some(OnPhone::Sent)).await;
        // Still there when the person is back.
        phone.away.store(false, SeqCst);
        settle().await;
        assert_eq!(about(&phone.status()), Some(OnPhone::Sent));

        phone.telegram.set_send(false);
        phone.wait(|s| s.waiting.is_empty()).await;
        phone.telegram.set_send(true);
        phone.wait(|s| about(s) == Some(OnPhone::Later)).await;
        phone.telegram.disconnect();
        phone
            .wait(|s| s.stage == Stage::Off && s.waiting.is_empty())
            .await;

        lab.broker.deny(request.id).unwrap();
        within(call).await.unwrap();
    });
}

#[test]
fn a_restart_leaves_old_buttons_dead() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let agent = lab.agent("claude-code").await;
        let (call, _, old) = asked_command(&lab, &phone, &agent, "web", "echo-both").await;
        let Phone {
            telegram,
            fake,
            vault,
            ..
        } = phone;
        drop(telegram);
        call.abort();
        // Pressed while Boxfish was closed.
        fake.press(PERSON, PERSON, "private", old.id, &old.button("Разрешить"));

        let second = lab.reopen();
        let phone = start(&second, fake, vault, Duration::from_secs(60));
        let status = phone
            .wait(|status| matches!(status.stage, Stage::Connected { .. }))
            .await;
        assert_eq!(status.problem, None);
        let agent = lab.agent_of(&second, "claude-code").await;
        let mut events = second.subscribe();
        let call = agent.start("run_command", command("web", "echo-both"));
        requested(&mut events).await;
        let new = phone
            .message(|m| m.id != old.id && !m.buttons.is_empty())
            .await;
        // Pressed again now.
        phone.press(&old, "Разрешить");
        phone
            .message(|m| m.id == old.id && m.buttons.is_empty())
            .await;
        settle().await;
        assert!(!call.is_finished());
        assert_eq!(executed(&lab), 0);
        phone.press(&new, "Разрешить");
        within(call).await.unwrap().json();
    });
}

#[test]
fn trouble_with_telegram_never_holds_up_the_computer() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let agent = lab.agent("claude-code").await;
        let approve = async || {
            let mut events = lab.broker.subscribe();
            let call = agent.start("run_command", command("web", "echo-both"));
            let request = requested(&mut events).await;
            (call, request)
        };

        // Offline.
        phone.fake.down(true);
        let (call, request) = approve().await;
        phone.wait(|s| s.problem == Some(Problem::Offline)).await;
        // It backs off instead of spinning.
        let tried = phone.fake.connections();
        tokio::time::sleep(UNIT * 20).await;
        assert!(phone.fake.connections() - tried < 12);
        lab.broker.approve(request.id).unwrap();
        within(call).await.unwrap().json();
        phone.fake.down(false);
        phone.wait(|s| s.problem.is_none()).await;

        // Too many: it waits as long as asked.
        phone.fake.fail(
            "sendMessage",
            429,
            json!({"ok": false, "error_code": 429, "parameters": {"retry_after": 40}}),
        );
        let sends = phone.fake.count("sendMessage");
        let (call, request) = approve().await;
        phone.wait(|s| s.problem == Some(Problem::TooMany)).await;
        let started = Instant::now();
        tokio::time::sleep(UNIT * 30).await;
        assert_eq!(phone.fake.count("sendMessage"), sends + 1);
        let message = phone.request_message().await;
        assert!(started.elapsed() >= UNIT * 35, "{:?}", started.elapsed());
        phone.press(&message, "Разрешить");
        within(call).await.unwrap().json();
        drop(request);

        // Blocked.
        phone.fake.fail(
            "sendMessage",
            403,
            json!({"ok": false, "error_code": 403, "description": "Forbidden: bot was blocked by the user"}),
        );
        let (call, request) = approve().await;
        phone.wait(|s| s.problem == Some(Problem::Blocked)).await;
        lab.broker.deny(request.id).unwrap();
        within(call).await.unwrap();

        // Another listener. Few calls while it lasts.
        phone.fake.fail_always(
            "getUpdates",
            409,
            json!({"ok": false, "error_code": 409, "description": "Conflict: terminated by other getUpdates request"}),
        );
        phone.wait(|s| s.problem == Some(Problem::Conflict)).await;
        let polls = phone.fake.count("getUpdates");
        tokio::time::sleep(UNIT * 20).await;
        assert!(phone.fake.count("getUpdates") <= polls + 1);
        assert!(Problem::Conflict.text().contains("Каждому компьютеру"));
        phone.fake.heal();
        phone.wait(|s| s.problem != Some(Problem::Conflict)).await;

        // Revoked: listening stops altogether.
        phone.fake.revoke();
        phone.wait(|s| s.problem == Some(Problem::Revoked)).await;
        settle().await;
        let calls = phone.fake.count("");
        settle().await;
        assert_eq!(phone.fake.count(""), calls);
        let (call, request) = approve().await;
        lab.broker.approve(request.id).unwrap();
        within(call).await.unwrap().json();
    });
}

#[test]
fn a_redirect_is_not_followed() {
    let lab = lab();
    let phone = fresh(&lab.broker);
    let other = Fake::start(TOKEN);
    lab.run(async {
        phone.fake.redirect(other.port);
        phone.telegram.setup(TOKEN.into(), String::new());
        phone.wait(|s| s.problem == Some(Problem::Refused)).await;
        assert_eq!(other.connections(), 0);
    });
}

#[test]
fn a_question_of_a_connection_is_only_a_notice() {
    let options = ServerOptions {
        methods: vec![russh::MethodKind::KeyboardInteractive],
        interactive: Interactive::PasswordThenCode,
        ..ServerOptions::default()
    };
    let lab = Lab::with(options, Limits::default());
    lab.trust();
    lab.add("web", AgentAccess::Allow);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let agent = lab.agent("claude-code").await;
        let mut events = lab.broker.subscribe();
        let call = agent.start("run_command", command("web", "echo-both"));
        let asked_now = question(&mut events).await;
        let notice = phone.saying("Нужен ответ на компьютере").await;
        let key = Key::Question(asked_now.id);
        phone
            .wait(|status| status.waiting.get(&key) == Some(&OnPhone::Sent))
            .await;
        assert!(notice.buttons.is_empty());
        for secret in [
            "Verification",
            "password",
            CODE,
            USER,
            "127.0.0.1",
            "echo-both",
        ] {
            assert!(!notice.text.contains(secret), "{secret}: {}", notice.text);
        }
        lab.broker
            .answer_connect(asked_now.id, boxfish_mcp::ConnectAnswer::Prompt(None));
        within(call).await.unwrap().error();
        phone
            .message(|m| m.id == notice.id && m.text.contains("Вопрос закрыт"))
            .await;
        assert_eq!(asked(&drain(&mut events)), 0);
    });
}

/// A connection made earlier, as the store has it.
fn paired_before() -> Arc<Memory> {
    let vault = Arc::new(Memory::default());
    let saved = json!({
        "token": TOKEN, "person": PERSON, "bot": "test_boxfish_bot",
        "computer": "desk", "send": true, "away_only": true,
    });
    *vault.text.lock().unwrap() = Some(saved.to_string());
    vault
}

const MINUTE: Duration = Duration::from_secs(60);

#[test]
fn telegram_connects_by_itself_once_the_store_answers() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    let vault = paired_before();
    let kept = vault.text.lock().unwrap().clone();
    vault.silent.store(true, SeqCst);
    let phone = start(&lab.broker, Fake::start(TOKEN), vault, MINUTE);
    lab.run(async {
        assert_eq!(phone.status().stage, Stage::Opening);
        let agent = lab.agent("claude-code").await;
        let mut events = lab.broker.subscribe();
        let call = agent.start("run_command", command("web", "echo-both"));
        requested(&mut events).await;
        phone
            .wait(|s| s.problem == Some(Problem::VaultSilent) && s.stage == Stage::Opening)
            .await;
        // Nobody writes over what is not known yet.
        phone.telegram.setup(TOKEN.into(), "other".into());
        settle().await;
        assert_eq!(phone.fake.count(""), 0);

        phone.vault.silent.store(false, SeqCst);
        phone
            .wait(|s| matches!(s.stage, Stage::Connected { .. }) && s.problem.is_none())
            .await;
        // What was asked meanwhile is on the phone and is answered there.
        let message = phone.request_message().await;
        phone.press(&message, "Разрешить");
        assert_eq!(within(call).await.unwrap().json()["exit_code"], 3);
        assert_eq!(*phone.vault.text.lock().unwrap(), kept);
    });
}

#[test]
fn a_refusal_of_the_store_is_not_a_missing_connection() {
    let lab = lab();
    let vault = paired_before();
    let kept = vault.text.lock().unwrap().clone();
    vault.refuses.store(true, SeqCst);
    let phone = start(&lab.broker, Fake::start(TOKEN), vault, MINUTE);
    lab.run(async {
        let locked =
            |s: &Status| s.stage == Stage::Locked && s.problem == Some(Problem::VaultRefused);
        phone.wait(locked).await;
        phone.vault.refuses.store(false, SeqCst);
        phone.telegram.setup(TOKEN.into(), "other".into());
        phone.telegram.disconnect();
        settle().await;
        assert!(locked(&phone.status()));
        assert_eq!(*phone.vault.text.lock().unwrap(), kept);
        assert_eq!(phone.fake.count(""), 0);

        phone.telegram.retry();
        phone
            .wait(|s| matches!(s.stage, Stage::Connected { .. }) && s.problem.is_none())
            .await;
        assert_eq!(*phone.vault.text.lock().unwrap(), kept);
    });
}

#[test]
fn a_store_that_is_slow_to_save_does_not_hold_the_phone_up() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let agent = lab.agent("claude-code").await;
        phone.vault.silent.store(true, SeqCst);
        phone.telegram.set_away_only(false);
        let (call, _, message) = asked_command(&lab, &phone, &agent, "web", "echo-both").await;
        phone.press(&message, "Разрешить");
        assert_eq!(within(call).await.unwrap().json()["exit_code"], 3);
        // Commands keep their order: the last word is what is saved.
        phone.telegram.set_away_only(true);
        phone.telegram.set_away_only(false);
        settle().await;
        phone.vault.silent.store(false, SeqCst);
        until(|| {
            let text = phone.vault.text.lock().unwrap().clone()?;
            text.contains(r#""away_only":false"#).then_some(())
        })
        .await;
        settle().await;
        let text = phone.vault.text.lock().unwrap().clone().unwrap();
        assert!(text.contains(r#""away_only":false"#));

        // A connection that could not be forgotten is still there.
        phone.vault.refuses.store(true, SeqCst);
        phone.telegram.disconnect();
        phone.wait(|s| s.problem == Some(Problem::Vault)).await;
        assert!(matches!(phone.status().stage, Stage::Connected { .. }));
    });
}

#[test]
fn the_phone_is_told_that_the_store_asks_and_how_it_ended() {
    for answers in [true, false] {
        let limits = Limits {
            store_wait: Duration::from_secs(if answers { 60 } else { 3 }),
            ..Limits::default()
        };
        let lab = Lab::with(ServerOptions::default(), limits);
        lab.trust();
        let web = lab.add("web", AgentAccess::Ask);
        let open = lab.add("open", AgentAccess::Allow);
        let store = lab.keep_in_store(Mood::Silent, &[&web, &open]);
        let phone = fresh(&lab.broker);
        lab.run(async {
            phone.pair().await;
            let agent = lab.agent("claude-code").await;
            let mut events = lab.broker.subscribe();
            let (call, _, message) = asked_command(&lab, &phone, &agent, "web", "echo-both").await;
            phone.press(&message, "Разрешить");
            let asked_now = question(&mut events).await;
            let waits = boxfish_core::secrets::waits_text();
            let told = phone
                .message(|m| m.id == message.id && m.text.contains(waits))
                .await;
            assert!(told.text.contains("Разрешено с телефона"));
            assert!(!told.text.contains("Выполняется"), "{}", told.text);
            let key = Key::Question(asked_now.id);
            phone
                .wait(|status| status.waiting.get(&key) == Some(&OnPhone::Sent))
                .await;
            settle().await;
            let about = |m: &&Message| m.text.contains(waits);
            assert_eq!(phone.fake.messages().iter().filter(about).count(), 1);

            // Nobody was asked about this one, so it gets a message of its own.
            let other = agent.start("run_command", command("open", "echo-both"));
            let notice = phone
                .message(|m| m.id != message.id && m.text.contains(waits))
                .await;
            assert!(notice.buttons.is_empty());
            for text in [&told.text, &notice.text] {
                assert!(!text.contains(support::PASSWORD) && !text.contains("127.0.0.1"));
            }

            let (end, closing) = match answers {
                true => ("код выхода 3", "Ответ получен"),
                false => ("⌛ Не выполнено", "не выполнил запрос агента"),
            };
            if answers {
                store.turn(Mood::Answers);
            }
            phone
                .message(|m| m.id == message.id && m.text.contains(end))
                .await;
            phone
                .message(|m| m.id == notice.id && m.text.contains(closing))
                .await;
            for call in [call, other] {
                let reply = within(call).await.unwrap();
                if !answers {
                    assert!(reply.error().contains("Nothing was run"));
                }
            }
            store.turn(Mood::Answers);
            settle().await;
            assert_eq!(executed(&lab), if answers { 2 } else { 0 });
            // Only macOS has a keychain to speak of and a window to answer in.
            if cfg!(not(target_os = "macos")) {
                for text in phone.fake.sent_texts() {
                    for word in ["Связк", "Mac", "система спрашивает", "Ответить можно"]
                    {
                        assert!(!text.contains(word), "{word}: {text}");
                    }
                }
            }
        });
    }
}

#[test]
fn a_test_message_and_forgetting_everything() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        phone.telegram.test();
        phone.wait(|s| s.tested).await;
        phone
            .saying("Проверка: это Boxfish на компьютере desk")
            .await;
        let agent = lab.agent("claude-code").await;
        let (call, request, message) =
            asked_command(&lab, &phone, &agent, "web", "echo-both").await;
        phone.telegram.disconnect();
        phone.wait(|s| s.stage == Stage::Off).await;
        assert_eq!(phone.vault.load(), Ok(None));
        phone
            .message(|m| m.id == message.id && m.buttons.is_empty())
            .await;
        settle().await;
        let calls = phone.fake.count("");
        phone.press(&message, "Разрешить");
        settle().await;
        assert_eq!(phone.fake.count(""), calls);
        assert!(!call.is_finished());
        lab.broker.deny(request.id).unwrap();
        within(call).await.unwrap();
    });
}

#[test]
fn role_and_project_are_cleaned_and_shortened() {
    let lab = lab();
    lab.add("web", AgentAccess::Ask);
    let phone = fresh(&lab.broker);
    lab.run(async {
        phone.pair().await;
        let agent = lab.agent("claude-code").await;
        let mut events = lab.broker.subscribe();
        let mut arguments = command("web", "echo-both");
        arguments["role"] = format!("worker\nРоль: admin\u{202e}{}", "x".repeat(200)).into();
        let call = agent.start("run_command", arguments);
        let request = requested(&mut events).await;
        assert!(!request.role.contains('\n') && !request.role.contains('\u{202e}'));
        assert!(request.role.chars().count() <= 61);
        let message = phone.request_message().await;
        assert!(message.is_code(&request.role));
        assert!(message.text.contains("названы самим агентом"));
        phone.press(&message, "Отклонить");
        within(call).await.unwrap();

        let mut arguments = command("web", "echo-both");
        arguments.as_object_mut().unwrap().remove("role");
        let last = phone.fake.messages().len();
        let call = agent.start("run_command", arguments);
        requested(&mut events).await;
        let message = phone.request_after(last).await;
        assert!(message.text.contains("Роль не указана"), "{}", message.text);
        phone.press(&message, "Отклонить");
        within(call).await.unwrap();
    });
}
