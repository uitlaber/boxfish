//! The second step of the card, temporary permissions on the page and in the
//! journal.

use super::*;
use std::{
    sync::{Arc, Mutex},
    time::{Instant, SystemTime},
};

/// Clocks a test moves forward by hand.
#[derive(Clone, Default)]
struct Hands(Arc<Mutex<Duration>>);

impl Hands {
    fn clock(&self) -> Clock {
        let hands = self.0.clone();
        Clock::new(move || {
            let moved = *hands.lock().unwrap();
            (Instant::now() + moved, SystemTime::now() + moved)
        })
    }

    fn pass(&self, seconds: u64) {
        *self.0.lock().unwrap() += Duration::from_secs(seconds);
    }
}

/// A production host `live` and an ordinary one `shop`.
fn with_live(cx: &mut TestAppContext, hands: &Hands) -> Stage {
    let stage = open(
        cx,
        Setup {
            clock: hands.clock(),
            tall: true,
            ..ready()
        },
    );
    let hosts = vec![
        live(&stage, "live", "Касса"),
        stage.host("shop", "Магазин", AgentAccess::Ask),
    ];
    stage.set_hosts(cx, hosts);
    stage
}

fn live(stage: &Stage, id: &str, name: &str) -> Host {
    let mut host = stage.host(id, name, AgentAccess::Ask);
    host.set_environment(Environment::Production);
    host
}

fn ask(stage: &Stage, agent: &Agent, host: &str) -> JoinHandle<Reply> {
    stage.start(agent, "run_command", run(host, "echo-both", "Проверяю"))
}

/// Opens the second step and lets the pause pass.
fn second_step(stage: &Stage, cx: &mut TestAppContext) {
    stage.card_up(cx, "request-for-time");
    stage.click(cx, "request-for-time");
    stage.arm(cx);
    assert!(stage.shows(cx, "pass-give"));
}

fn passes(stage: &Stage, cx: &mut TestAppContext) -> usize {
    stage
        .agents
        .read_with(cx, |agents, _| agents.passes().len())
}

fn give_label(stage: &Stage, cx: &mut TestAppContext) -> String {
    stage.label(cx, "pass-give").unwrap()
}

fn type_amount(stage: &Stage, cx: &mut TestAppContext, text: &str) {
    stage.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("pass-amount", cx);
        window.press("secondary-a", cx);
        window.press("backspace", cx);
        if !text.is_empty() {
            window.input(text, cx);
        }
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_term_is_chosen_before_anything_is_given(cx: &mut TestAppContext) {
    let stage = with_live(cx, &Hands::default());
    let agent = stage.agent("claude-code");
    let call = ask(&stage, &agent, "live");
    stage.wait(cx, "the first request", |cx| stage.waiting(cx) == 1);
    let write = json!({"host": "live", "path": "/home/tester/note.txt", "content": "x",
                       "reason": "Записываю"});
    let other = stage.start(&agent, "write_file", write);
    stage.wait(cx, "both requests", |cx| stage.waiting(cx) == 2);
    second_step(&stage, cx);
    assert_eq!(
        stage.label(cx, "card-title").unwrap(),
        "Дать агенту полный доступ на время?"
    );
    assert!(!stage.shows(cx, "request-allow") && !stage.shows(cx, "request-deny"));
    // Nothing is chosen, and the button says so and does nothing.
    assert_eq!(give_label(&stage, cx), "Выбери срок");
    assert!(!stage.shows(cx, "pass-until"));
    stage.click(cx, "pass-give");
    assert_eq!((passes(&stage, cx), stage.waiting(cx)), (0, 2));
    // Everything that will run at once is named, also what is behind.
    assert_eq!(stage.label(cx, "pass-now-0").unwrap(), "echo-both");
    assert_eq!(
        stage.label(cx, "pass-now-1").unwrap(),
        "Записать файл: /home/tester/note.txt"
    );

    stage.click(cx, "pass-hour");
    assert_eq!(give_label(&stage, cx), "Дать доступ на 1 час");
    stage.click(cx, "pass-quarter");
    assert_eq!(give_label(&stage, cx), "Дать доступ на 15 минут");
    let until = stage.label(cx, "pass-until").unwrap();
    assert!(until.starts_with("Доступ до "), "{until}");
    assert_eq!(passes(&stage, cx), 0);
    stage.click(cx, "pass-give");
    stage.reply(cx, call).json();
    stage.reply(cx, other).json();
    assert_eq!((passes(&stage, cx), stage.waiting(cx)), (1, 0));
    assert!(!stage.shows(cx, "agent-card"));

    // From now on there is no card.
    let call = ask(&stage, &agent, "live");
    stage.reply(cx, call).json();
    assert!(!stage.shows(cx, "agent-card"));
}

#[gpui_kit::test]
fn only_a_production_host_offers_it(cx: &mut TestAppContext) {
    let stage = with_live(cx, &Hands::default());
    let agent = stage.agent("claude-code");
    let call = ask(&stage, &agent, "shop");
    stage.card_up(cx, "request-allow");
    assert!(!stage.shows(cx, "request-for-time"));
    assert!(stage.shows(cx, "request-always"));
    stage.click(cx, "request-allow");
    stage.reply(cx, call).json();
}

#[gpui_kit::test]
fn the_buttons_rest_after_every_turn(cx: &mut TestAppContext) {
    let stage = with_live(cx, &Hands::default());
    let agent = stage.agent("claude-code");
    let call = ask(&stage, &agent, "live");
    stage.card_up(cx, "request-for-time");
    let armed = |cx: &mut TestAppContext| stage.card.read_with(cx, |card, _| card.is_armed());
    stage.click(cx, "request-for-time");
    assert!(!armed(cx));
    // Too early: neither a term nor the way back.
    stage.click(cx, "pass-quarter");
    assert_eq!(give_label(&stage, cx), "Выбери срок");
    stage.click(cx, "pass-back");
    assert!(stage.shows(cx, "pass-give"));
    stage.arm(cx);
    stage.click(cx, "pass-quarter");
    stage.click(cx, "pass-back");
    assert!(!armed(cx));
    stage.click(cx, "request-allow");
    assert_eq!(stage.waiting(cx), 1);
    assert!(!call.is_finished());
    stage.arm(cx);
    // What was chosen before is not kept.
    stage.click(cx, "request-for-time");
    stage.arm(cx);
    assert_eq!(give_label(&stage, cx), "Выбери срок");
    stage.click(cx, "pass-back");
    stage.arm(cx);
    stage.click(cx, "request-allow");
    stage.reply(cx, call).json();
    assert_eq!(passes(&stage, cx), 0);
}

#[gpui_kit::test]
fn an_own_term_is_checked_and_enter_gives_nothing(cx: &mut TestAppContext) {
    let hands = Hands::default();
    let stage = with_live(cx, &hands);
    let agent = stage.agent("claude-code");
    let call = ask(&stage, &agent, "live");
    second_step(&stage, cx);
    assert!(!stage.shows(cx, "pass-amount"));
    stage.click(cx, "pass-own");
    assert!(stage.shows(cx, "pass-amount"));
    let empty = "Впиши число: от 1 минуты до 24 часов";
    let number = "Нужно целое число, например 45";
    let (short, long) = ("Не меньше 1 минуты", "Не больше 24 часов");
    let cases = [
        (false, "", Err(empty)),
        (false, "0", Err(short)),
        (false, "1", Ok("1 минуту")),
        (false, "45", Ok("45 минут")),
        (false, " 90 ", Ok("1 час 30 минут")),
        (false, "1440", Ok("24 часа")),
        (false, "1441", Err(long)),
        (false, "abc", Err(number)),
        (false, "1.5", Err(number)),
        (false, "-5", Err(number)),
        (false, "99999999999999999999999", Err(long)),
        (true, "0", Err(short)),
        (true, "1", Ok("1 час")),
        (true, "24", Ok("24 часа")),
        (true, "25", Err(long)),
        (true, "", Err(empty)),
    ];
    for (hours, typed, expected) in cases {
        stage.click(cx, if hours { "pass-hours" } else { "pass-minutes" });
        type_amount(&stage, cx, typed);
        match expected {
            Ok(term) => {
                assert_eq!(
                    give_label(&stage, cx),
                    format!("Дать доступ на {term}"),
                    "{typed}"
                );
                assert!(stage.shows(cx, "pass-until") && !stage.shows(cx, "pass-why"));
            }
            Err(why) => {
                assert_eq!(give_label(&stage, cx), "Выбери срок", "{typed}");
                assert_eq!(stage.label(cx, "pass-why").unwrap(), why, "{typed}");
                stage.click(cx, "pass-give");
                assert_eq!(passes(&stage, cx), 0);
            }
        }
    }

    stage.click(cx, "pass-minutes");
    type_amount(&stage, cx, "45");
    for key in ["enter", "secondary-enter", "shift-enter"] {
        stage.in_window(cx, |window, cx| window.press(key, cx));
        cx.run_until_parked();
    }
    assert_eq!((passes(&stage, cx), stage.waiting(cx)), (0, 1));
    assert!(!call.is_finished());
    assert_eq!(give_label(&stage, cx), "Дать доступ на 45 минут");
    stage.click(cx, "pass-give");
    stage.reply(cx, call).json();
    hands.pass(44 * 60);
    assert_eq!(passes(&stage, cx), 1);
    hands.pass(60);
    assert_eq!(passes(&stage, cx), 0);
}

/// The keyboard belongs to the person: the card takes it only for the field
/// they asked for, and gives it back.
#[gpui_kit::test]
fn the_card_does_not_take_the_keyboard(cx: &mut TestAppContext) {
    let stage = with_live(cx, &Hands::default());
    let agent = stage.agent("claude-code");
    let call = ask(&stage, &agent, "shop");
    stage.card_up(cx, "request-deny");
    stage.click(cx, "request-deny");
    stage.reply(cx, call).error();
    // The person types into the search of the journal.
    stage.click(cx, "journal-search");
    let focus = |cx: &mut TestAppContext| stage.in_window(cx, |window, cx| window.focused(cx));
    let before = focus(cx);
    assert!(before.is_some());
    let call = ask(&stage, &agent, "live");
    stage.card_up(cx, "request-for-time");
    assert_eq!(focus(cx), before);
    stage.click(cx, "request-for-time");
    stage.arm(cx);
    assert_eq!(focus(cx), before);
    stage.click(cx, "pass-quarter");
    assert_eq!(focus(cx), before);
    stage.click(cx, "pass-own");
    assert_ne!(focus(cx), before);
    stage.click(cx, "pass-back");
    assert_eq!(focus(cx), before);
    stage.arm(cx);
    stage.click(cx, "request-deny");
    stage.reply(cx, call).error();
}

#[gpui_kit::test]
fn the_step_closes_with_its_request(cx: &mut TestAppContext) {
    let stage = with_live(cx, &Hands::default());
    let first = stage.agent("claude-code");
    let second = stage.agent("codex");
    let call = ask(&stage, &first, "live");
    stage.wait(cx, "the first request", |cx| stage.waiting(cx) == 1);
    let next = ask(&stage, &second, "live");
    stage.wait(cx, "the second request", |cx| stage.waiting(cx) == 2);
    second_step(&stage, cx);
    // What another agent wants is not part of it.
    assert!(!stage.shows(cx, "pass-now-1"));
    stage.click(cx, "pass-hour");
    call.abort();
    stage.wait(cx, "the request to go", |cx| stage.waiting(cx) == 1);
    // The next one is on its first step, and its buttons rest.
    assert!(!stage.shows(cx, "pass-give"));
    assert!(!stage.card.read_with(cx, |card, _| card.is_armed()));
    second_step(&stage, cx);
    assert_eq!(give_label(&stage, cx), "Выбери срок");
    assert!(stage.label(cx, "card-agent").unwrap().contains("codex"));

    // The host changed: the request and its step are gone.
    let mut moved = live(&stage, "live", "Касса");
    moved.user = "root".into();
    stage.set_hosts(cx, vec![moved]);
    stage.reply(cx, next).error();
    assert!(!stage.shows(cx, "agent-card"));
    assert_eq!(passes(&stage, cx), 0);
}

#[gpui_kit::test]
fn the_page_lists_it_and_the_journal_marks_it(cx: &mut TestAppContext) {
    let stage = with_live(cx, &Hands::default());
    let agent = stage.agent("claude-code");
    assert_eq!(
        stage.label(cx, "agent-host-live").unwrap(),
        "Касса: спрашивает"
    );
    assert!(!stage.shows(cx, "passes-title"));
    let call = ask(&stage, &agent, "live");
    second_step(&stage, cx);
    stage.click(cx, "pass-quarter");
    stage.click(cx, "pass-give");
    stage.reply(cx, call).json();
    stage.wait(cx, "the journal", |cx| stage.shows(cx, "journal-1"));

    let row = stage.label(cx, "pass-row-0").unwrap();
    assert!(
        row.starts_with("claude-code делает всё без вопросов на Касса, осталось 1"),
        "{row}"
    );
    assert!(row.contains(", до "), "{row}");
    assert_eq!(
        stage.label(cx, "agent-host-live").unwrap(),
        "Касса: без вопросов"
    );
    assert_eq!(
        stage.label(cx, "agent-host-shop").unwrap(),
        "Магазин: спрашивает"
    );
    let ran = stage.journal(cx, 0);
    assert!(
        ran.contains("echo-both") && ran.ends_with("По временному разрешению"),
        "{ran}"
    );
    let given = stage.journal(cx, 1);
    assert!(
        given.contains("Разрешено всё на 15 минут") && given.ends_with("Выдано тобой"),
        "{given}"
    );
    // The line has nothing more to tell, and does not excuse itself for it.
    stage.click(cx, "journal-1");
    assert!(stage.shows(cx, "journal-command"));
    assert!(!stage.shows(cx, "journal-no-record"));

    stage.click(cx, "pass-end-0");
    assert_eq!(passes(&stage, cx), 0);
    stage.wait(cx, "the end", |cx| !stage.shows(cx, "passes-title"));
    let ended = stage.journal(cx, 0);
    assert!(
        ended.contains("Временное разрешение кончилось") && ended.ends_with("Забрано тобой"),
        "{ended}"
    );
    assert_eq!(
        stage.label(cx, "agent-host-live").unwrap(),
        "Касса: спрашивает"
    );
    let call = ask(&stage, &agent, "live");
    stage.card_up(cx, "request-deny");
    stage.click(cx, "request-deny");
    stage.reply(cx, call).error();
}

#[gpui_kit::test]
fn the_second_step_fits_any_window(cx: &mut TestAppContext) {
    let stage = with_live(cx, &Hands::default());
    let agent = stage.agent("Агент с длинным именем, которое не помещается в строку");
    let call = ask(&stage, &agent, "live");
    second_step(&stage, cx);
    stage.click(cx, "pass-own");
    type_amount(&stage, cx, "1439");
    for (width, height) in [(1180., 740.), (720., 460.), (380., 360.)] {
        cx.simulate_window_resize(stage.window.into(), size(px(width), px(height)));
        stage.frame(cx);
        let view = Bounds::new(Default::default(), size(px(width), px(height)));
        let card = stage.bounds(cx, "agent-card");
        assert!(inside(card, view), "card {card:?} at {width}x{height}");
        let [back, give] = ["pass-back", "pass-give"].map(|id| stage.bounds(cx, id));
        assert!(inside(back, card) && inside(give, card), "{width}");
        assert!(!back.intersects(&give), "{width}");
    }
    stage.click(cx, "pass-back");
    stage.arm(cx);
    for width in [720., 380.] {
        cx.simulate_window_resize(stage.window.into(), size(px(width), px(460.)));
        stage.frame(cx);
        let card = stage.bounds(cx, "agent-card");
        let buttons =
            ["request-for-time", "request-deny", "request-allow"].map(|id| stage.bounds(cx, id));
        for (at, button) in buttons.iter().enumerate() {
            assert!(inside(*button, card), "{at} at {width}");
            assert!(buttons[at + 1..].iter().all(|b| !button.intersects(b)));
        }
    }
    stage.click(cx, "request-deny");
    stage.reply(cx, call).error();
}

const LONG_HOST: &str = "shop-a-very-long-production-database-host-for-a-narrow-window";

/// Whoever sees the button sees what it means, wherever the text is scrolled.
#[gpui_kit::test]
fn that_data_may_be_deleted_is_always_said_over_the_button(cx: &mut TestAppContext) {
    let stage = with_live(cx, &Hands::default());
    stage.set_hosts(cx, vec![live(&stage, "live", LONG_HOST)]);
    let agent = stage.agent("Агент с длинным именем, которое не помещается в строку");
    let mut calls = Vec::new();
    for waiting in 1..=4 {
        calls.push(ask(&stage, &agent, "live"));
        stage.wait(cx, "the request", |cx| stage.waiting(cx) == waiting);
    }
    assert!(!stage.shows(cx, "pass-danger"));
    second_step(&stage, cx);
    stage.click(cx, "pass-own");
    type_amount(&stage, cx, "1440");
    for (language, said) in [
        (
            boxfish_lang::Language::Russian,
            "Агент сможет удалять данные: Boxfish не спросит",
        ),
        (
            boxfish_lang::Language::English,
            "The agent will be able to delete data: Boxfish will not ask",
        ),
    ] {
        let _language = boxfish_lang::Here::new(language);
        for (width, height) in [(1180., 740.), (720., 460.), (380., 360.)] {
            cx.simulate_window_resize(stage.window.into(), size(px(width), px(height)));
            stage.in_window(cx, |window, _| window.refresh());
            stage.frame(cx);
            assert_eq!(stage.label(cx, "pass-danger").unwrap(), said);
            let card = stage.bounds(cx, "agent-card");
            let place = |cx: &mut TestAppContext| {
                ["pass-danger", "pass-give"].map(|id| stage.bounds(cx, id))
            };
            let [danger, give] = place(cx);
            assert!(
                inside(danger, card),
                "{width}x{height}: {danger:?} {card:?}"
            );
            assert!(inside(give, card), "{width}x{height}");
            assert!(danger.bottom() <= give.top(), "{width}x{height}");
            assert!(danger.size.height >= px(13.), "{width}x{height}");
            // Something is left for the text, and it scrolls without them.
            assert!(danger.top() - card.top() > px(100.), "{width}x{height}");
            let text = stage.top(cx, "card-title");
            let over = point(card.center().x, card.top() + px(20.));
            for by in [-300., 600.] {
                stage.wheel(cx, over, by);
                assert_eq!(place(cx), [danger, give], "{width}x{height}");
                if by < 0. {
                    assert!(stage.top(cx, "card-title") < text, "{width}x{height}");
                }
            }
        }
    }
    stage.broker.stop_all();
    for call in calls {
        stage.reply(cx, call).error();
    }
}

/// The strips in a window of their own, over the same permissions.
struct Strips {
    window: WindowHandle<Root>,
    view: Entity<crate::PassStrips>,
}

impl Strips {
    fn open(stage: &Stage, cx: &mut TestAppContext) -> Self {
        let agents = stage.agents.clone();
        let mut made = None;
        let window = cx.open_window(size(px(1180.), px(200.)), |window, cx| {
            let view = cx.new(|cx| crate::PassStrips::new(agents, cx));
            made = Some(view.clone());
            Root::new(view, window, cx)
        });
        let view = made.unwrap();
        Self { window, view }
    }

    /// Where the parts of a strip are in a window of this width, and what the
    /// names on it read.
    fn at(&self, cx: &mut TestAppContext, width: f32, at: usize) -> Strip {
        cx.simulate_window_resize(self.window.into(), size(px(width), px(200.)));
        cx.run_until_parked();
        let [agent, host, take] = cx
            .update_window(self.window.into(), |_, window, cx| {
                window.refresh();
                window.render_frame(cx);
                ["agent", "host", "take"].map(|part| {
                    let id = match part {
                        "take" => format!("pass-take-{at}"),
                        part => format!("pass-strip-{part}-{at}"),
                    };
                    window.find(gpui_kit::SharedString::from(id)).bounds()
                })
            })
            .unwrap();
        let [agent_reads, host_reads] = ["agent", "host"].map(|part| {
            let id = format!("pass-strip-{part}-{at}");
            self.view.read_with(cx, |view, _| view.names[&id].text())
        });
        Strip {
            agent,
            host,
            take,
            agent_reads,
            host_reads,
        }
    }
}

#[derive(Debug)]
struct Strip {
    agent: Bounds<Pixels>,
    host: Bounds<Pixels>,
    take: Bounds<Pixels>,
    agent_reads: String,
    host_reads: String,
}

/// A permission for an hour on the host `id`.
fn give(stage: &Stage, cx: &mut TestAppContext, agent: &Agent, id: &str) {
    let before = passes(stage, cx);
    let call = ask(stage, agent, id);
    stage.wait(cx, "the request", |cx| stage.waiting(cx) == 1);
    let request = stage.broker.pending()[0].id;
    let hour = Duration::from_secs(60 * 60);
    stage.broker.approve_for(request, hour).unwrap();
    stage.reply(cx, call).json();
    stage.wait(cx, "the permission", |cx| passes(stage, cx) == before + 1);
}

const LONG_AGENT: &str =
    "Агент, который назвал себя так длинно, что не влезет ни в одну полосу и ни в одно окно";

const LANGUAGES: [boxfish_lang::Language; 2] = [
    boxfish_lang::Language::Russian,
    boxfish_lang::Language::English,
];

#[gpui_kit::test]
fn a_strip_shortens_a_long_agent_before_the_host(cx: &mut TestAppContext) {
    let stage = with_live(cx, &Hands::default());
    let strips = Strips::open(&stage, cx);
    for (name, host) in [
        ("claude-code", LONG_HOST),
        ("codex", LONG_HOST),
        // There is room for both.
        ("claude", "Касса"),
        ("claude backend", "Касса"),
        (LONG_AGENT, LONG_HOST),
        (LONG_AGENT, "Касса"),
        // Cuts fall between characters, and a strip stays one line.
        (
            LONG_AGENT,
            "Касса 🧾👩‍💻 у главного входа 🧾👩‍💻\nвторой этаж, зал 2",
        ),
    ] {
        stage.set_hosts(cx, vec![live(&stage, "live", host)]);
        let agent = stage.agent(name);
        give(&stage, cx, &agent, "live");
        for language in LANGUAGES {
            let _language = boxfish_lang::Here::new(language);
            let whole = strips.at(cx, 1600., 0);
            let strip = strips.at(cx, 720., 0);
            let said = format!("{name}: {strip:?}");
            if name != LONG_AGENT {
                assert_eq!(strip.agent_reads, name, "{said}");
                let lost = whole.agent.size.width - strip.agent.size.width;
                assert!(lost < px(0.01), "{said}");
            } else {
                assert!(strip.agent_reads.ends_with('…'), "{said}");
                assert!(strip.agent.size.width >= px(96.), "{said}");
            }
            if host == "Касса" {
                assert_eq!(strip.host_reads, host, "{said}");
            } else {
                // Both ends of a cut host are on the screen.
                let line = host.replace('\n', " ");
                if strip.host_reads != line {
                    let (start, end) = strip.host_reads.split_once('…').expect(&said);
                    assert!(!start.is_empty() && !end.is_empty(), "{said}");
                    assert!(line.starts_with(start) && line.ends_with(end), "{said}");
                }
            }
            assert!(!strip.host_reads.contains('\n'), "{said}");
            // A short host is whole, a long one is never cut to nothing.
            let least = whole.host.size.width.min(px(72.));
            assert!(strip.host.size.width >= least, "{said}");
            assert!(strip.agent.right() < strip.host.left(), "{said}");
            assert!(strip.host.right() < strip.take.left(), "{said}");
            assert!(strip.take.right() <= px(720.), "{said}");
        }
        stage.hang_up(agent);
        stage.wait(cx, "the end", |cx| passes(&stage, cx) == 0);
    }
}

/// Whoever takes a permission back has to see on which server.
#[gpui_kit::test]
fn alike_long_hosts_are_told_apart_on_a_narrow_strip(cx: &mut TestAppContext) {
    let stage = with_live(cx, &Hands::default());
    let strips = Strips::open(&stage, cx);
    let hosts = ["production-database-eu-1", "production-database-eu-2"];
    stage.set_hosts(
        cx,
        vec![live(&stage, "one", hosts[0]), live(&stage, "two", hosts[1])],
    );
    let agent = stage.agent(LONG_AGENT);
    give(&stage, cx, &agent, "one");
    give(&stage, cx, &agent, "two");
    for language in LANGUAGES {
        let _language = boxfish_lang::Here::new(language);
        let [one, two] = [0, 1].map(|at| strips.at(cx, 720., at));
        assert_ne!(one.host_reads, two.host_reads);
        for strip in [&one, &two] {
            let number = strip.host_reads.chars().last().unwrap();
            assert!(matches!(number, '1' | '2'), "{strip:?}");
            assert!(strip.take.right() <= px(720.), "{strip:?}");
        }
        // Narrower still, the ends stay.
        let [one, two] = [0, 1].map(|at| strips.at(cx, 600., at));
        assert_ne!(one.host_reads, two.host_reads, "{one:?} {two:?}");
    }
    // The spoken label keeps the whole names, as far as the broker keeps them.
    let said = stage.agents.read_with(cx, |agents, _| {
        agents.passes()[0].agent.claimed_name.clone()
    });
    let spoken = cx
        .update_window(strips.window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.find("pass-strip-0").label().map(str::to_string)
        })
        .unwrap()
        .unwrap();
    assert!(spoken.contains(&said), "{spoken}");
    assert!(hosts.iter().any(|host| spoken.contains(host)), "{spoken}");
    stage.hang_up(agent);
    stage.wait(cx, "the end", |cx| passes(&stage, cx) == 0);
}

/// The strips move up when a permission ends, and the pointer may rest there.
#[gpui_kit::test]
fn a_tooltip_does_not_stay_over_another_server(cx: &mut TestAppContext) {
    let stage = with_live(cx, &Hands::default());
    let strips = Strips::open(&stage, cx);
    stage.set_hosts(
        cx,
        vec![live(&stage, "one", "eu-1"), live(&stage, "two", "eu-2")],
    );
    let agent = stage.agent("claude");
    give(&stage, cx, &agent, "one");
    give(&stage, cx, &agent, "two");
    // What the tooltip says once it had time to come up.
    let said = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        cx.update_window(strips.window.into(), |_, window, cx| {
            window.render_frame(cx);
            let tip = window.try_find("pass-tip-host");
            tip.and_then(|tip| tip.label().map(str::to_string))
        })
        .unwrap()
    };
    cx.update_window(strips.window.into(), |_, window, cx| {
        window.render_frame(cx);
        window.hover("pass-strip-0", cx);
    })
    .unwrap();
    assert_eq!(said(cx).as_deref(), Some("eu-1"));
    let first = stage
        .agents
        .read_with(cx, |agents, _| agents.passes()[0].id);
    stage
        .agents
        .update(cx, |agents, cx| agents.take_back(first, cx));
    stage.wait(cx, "the end", |cx| passes(&stage, cx) == 1);
    let after = said(cx);
    assert_ne!(after.as_deref(), Some("eu-1"), "over the strip of eu-2");
    stage.hang_up(agent);
    stage.wait(cx, "the end", |cx| passes(&stage, cx) == 0);
}

/// What the list of the page reads for the names of a permission.
fn listed(stage: &Stage, cx: &mut TestAppContext, at: usize) -> [(String, Bounds<Pixels>); 2] {
    ["agent", "host"].map(|part| {
        let id = format!("pass-row-{part}-{at}");
        let bounds = stage.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window
                .find(gpui_kit::SharedString::from(id.clone()))
                .bounds()
        });
        let text = stage
            .page
            .read_with(cx, |page, cx| page.passes.read(cx).names[&id].text());
        (text, bounds)
    })
}

#[gpui_kit::test]
fn alike_hosts_are_told_apart_in_the_list_of_the_page(cx: &mut TestAppContext) {
    let stage = with_live(cx, &Hands::default());
    let hosts = ["production-database-eu-1", "production-database-eu-2"];
    stage.set_hosts(
        cx,
        vec![live(&stage, "one", hosts[0]), live(&stage, "two", hosts[1])],
    );
    // A window of 720 less the narrow navigation beside the page.
    cx.simulate_window_resize(stage.window.into(), size(px(672.), px(460.)));
    for name in [LONG_AGENT, "codex"] {
        let agent = stage.agent(name);
        give(&stage, cx, &agent, "one");
        give(&stage, cx, &agent, "two");
        for language in LANGUAGES {
            let _language = boxfish_lang::Here::new(language);
            stage.in_window(cx, |window, _| window.refresh());
            stage.frame(cx);
            let rows = [0, 1].map(|at| listed(&stage, cx, at));
            let said = format!("{name}: {rows:?}");
            assert_ne!(rows[0][1].0, rows[1][1].0, "{said}");
            for (at, [agent, host]) in rows.iter().enumerate() {
                if name == LONG_AGENT {
                    assert!(agent.0.ends_with('…'), "{said}");
                    assert!(agent.1.size.width >= px(96.), "{said}");
                } else {
                    assert_eq!(agent.0, name, "{said}");
                }
                assert!(host.0.ends_with("-1") || host.0.ends_with("-2"), "{said}");
                assert!(host.0.starts_with("prod"), "{said}");
                let take = stage.bounds(cx, ["pass-end-0", "pass-end-1"][at]);
                assert!(host.1.right() < agent.1.left(), "{said}");
                assert!(agent.1.right() < take.left(), "{said}");
                assert!(take.right() <= px(672.), "{said}");
                let row = stage.label(cx, ["pass-row-0", "pass-row-1"][at]);
                assert!(hosts.iter().any(|h| row.as_ref().unwrap().contains(h)));
            }
        }
        stage.hang_up(agent);
        stage.wait(cx, "the end", |cx| passes(&stage, cx) == 0);
    }
}

#[gpui_kit::test]
fn a_tooltip_of_endless_names_stays_in_the_window(cx: &mut TestAppContext) {
    let stage = with_live(cx, &Hands::default());
    let strips = Strips::open(&stage, cx);
    let endless = "очень-длинное-имя ".repeat(90);
    stage.set_hosts(cx, vec![live(&stage, "live", &endless)]);
    let agent = stage.agent(&endless);
    give(&stage, cx, &agent, "live");
    let view = Bounds::new(Default::default(), size(px(720.), px(460.)));
    for (window, over) in [
        (strips.window, "pass-strip-0"),
        (stage.window, "pass-row-0"),
    ] {
        cx.simulate_window_resize(window.into(), view.size);
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.hover(over, cx);
        })
        .unwrap();
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            for id in ["pass-tip-agent", "pass-tip-host"] {
                let tip = window.find(id).bounds();
                assert!(inside(tip, view), "{over} {id}: {tip:?}");
            }
        })
        .unwrap();
    }
    stage.hang_up(agent);
    stage.wait(cx, "the end", |cx| passes(&stage, cx) == 0);
}

#[gpui_kit::test]
fn odd_names_stay_one_line_in_the_list_of_the_page(cx: &mut TestAppContext) {
    let stage = with_live(cx, &Hands::default());
    let odd = "Касса 🧾👩‍💻 у главного входа 🧾👩‍💻\nвторой этаж, зал 2";
    stage.set_hosts(
        cx,
        vec![live(&stage, "plain", "Касса"), live(&stage, "odd", odd)],
    );
    cx.simulate_window_resize(stage.window.into(), size(px(672.), px(460.)));
    let plain = stage.agent("codex");
    give(&stage, cx, &plain, "plain");
    let strange = stage.agent("агент 🤖\nиз двух строк, который назвал себя очень длинно");
    give(&stage, cx, &strange, "odd");
    for language in LANGUAGES {
        let _language = boxfish_lang::Here::new(language);
        stage.in_window(cx, |window, _| window.refresh());
        stage.frame(cx);
        let [plain, odd] = [0, 1].map(|at| listed(&stage, cx, at));
        for (part, (text, bounds)) in odd.iter().enumerate() {
            assert!(!text.contains('\n'), "{text}");
            assert_eq!(bounds.size.height, plain[part].1.size.height, "{text}");
        }
    }
    stage.hang_up(plain);
    stage.hang_up(strange);
    stage.wait(cx, "the end", |cx| passes(&stage, cx) == 0);
}
