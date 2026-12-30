//! Logic and UI tests. The tunnels run through the core's test SSH server on
//! 127.0.0.1.

#[path = "../../core/tests/common/mod.rs"]
mod server;

use crate::{
    Connector, Owner, SnippetChange, SnippetEvent, SnippetView, Snippets, TunnelDraft, TunnelState,
    Tunnels, TunnelsEvent, TunnelsPage, browser_url, host_removal_note, paste_text, run_bytes,
};
use boxfish_core::model::{AuthMethod, Environment, Host, Snippet, Tunnel};
use boxfish_core::ssh::{self, ConnectEvent, ConnectOptions, Session, known_hosts};
use boxfish_core::store::Store;
use boxfish_terminal::{Paste, TermMode, prepare_paste};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Modifiers, MouseButton, SharedString, Task,
    TestAppContext, VisualTestContext, Window, WindowHandle, base::Root, px, size,
    test::TestWindowExt as _,
};
use server::{ServerOptions, TestServer, USER};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::{Duration, Instant};

fn snippet(id: &str, name: &str, command: &str) -> Snippet {
    Snippet {
        id: id.into(),
        name: name.into(),
        command: command.into(),
    }
}

/// Two hosts, the second of them a production one.
fn store(dir: &std::path::Path) -> Store {
    let (mut store, _) = Store::open(dir).unwrap();
    let mut web = Host::new("web", "web.example");
    web.id = "web".into();
    web.snippets = vec![
        snippet("logs", "Логи", "tail -f app.log"),
        snippet("pull", "Обновить", "cd /srv\ngit pull\n"),
    ];
    let mut db = Host::new("db", "db.example");
    db.id = "db".into();
    db.environment = Environment::Production;
    db.snippets = vec![snippet("size", "Размер баз", "psql -c '\\l+'")];
    store.hosts = vec![web, db];
    store.shared_snippets = vec![snippet("df", "Место на дисках", "df -h")];
    store
}

fn ids(list: &[Snippet]) -> Vec<&str> {
    list.iter().map(|s| s.id.as_str()).collect()
}

#[test]
fn changes_add_edit_reorder_and_move_snippets() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = store(dir.path());
    let web = Owner::Host("web".into());
    let move_to = |id: &str, to: &Owner, before: Option<&str>| SnippetChange::Move {
        id: id.into(),
        to: to.clone(),
        before: before.map(Into::into),
    };

    assert!(move_to("pull", &web, Some("logs")).apply(&mut store));
    assert_eq!(ids(&store.hosts[0].snippets), ["pull", "logs"]);
    assert!(move_to("logs", &Owner::Shared, None).apply(&mut store));
    assert_eq!(ids(&store.shared_snippets), ["df", "logs"]);
    assert!(move_to("logs", &web, Some("pull")).apply(&mut store));
    assert_eq!(ids(&store.hosts[0].snippets), ["logs", "pull"]);

    // Nothing is lost when the destination has gone.
    let gone = Owner::Host("gone".into());
    assert!(!move_to("logs", &gone, None).apply(&mut store));
    let edit = SnippetChange::Edit {
        owner: gone,
        snippet: snippet("logs", "x", "y"),
    };
    assert!(!edit.apply(&mut store));
    assert_eq!(ids(&store.hosts[0].snippets), ["logs", "pull"]);

    let edit = SnippetChange::Edit {
        owner: Owner::Host("db".into()),
        snippet: snippet("logs", "Журнал", "journalctl -f"),
    };
    assert!(edit.apply(&mut store));
    assert_eq!(ids(&store.hosts[1].snippets), ["size", "logs"]);
    assert!(SnippetChange::Delete { id: "logs".into() }.apply(&mut store));
    assert!(!SnippetChange::Delete { id: "logs".into() }.apply(&mut store));
}

#[test]
fn inserting_never_presses_enter() {
    for command in [
        "ls\n",
        "ls\r\n\r\n",
        "cd /srv\ngit pull\n",
        "a\x1b[201~\nrm -rf x\n",
        "echo \x03\x04 hi\r",
    ] {
        let text = paste_text(command);
        assert!(!text.ends_with('\n') && !text.contains(['\r', '\x1b', '\x03', '\x04']));
        match prepare_paste(&text, TermMode::empty()) {
            // Without bracketed paste only a single line goes unasked.
            Paste::Send(bytes) => assert!(!bytes.contains(&b'\r'), "{command:?}"),
            Paste::Confirm { .. } => assert!(text.contains('\n')),
        }
        let Paste::Send(bytes) = prepare_paste(&text, TermMode::BRACKETED_PASTE) else {
            panic!("bracketed paste asks nothing");
        };
        assert!(bytes.starts_with(b"\x1b[200~") && bytes.ends_with(b"\x1b[201~"));
    }
    assert_eq!(run_bytes("cd /srv\r\ngit pull\n\n"), b"cd /srv\rgit pull\r");
    // What is invisible on screen is not sent either.
    assert_eq!(paste_text("rm \u{202e}txt.a"), "rm txt.a");
}

#[test]
fn the_tunnel_form_is_checked() {
    let draft = |local: &str, host: &str, remote: &str| TunnelDraft {
        host_id: Some("web".into()),
        local_port: local.into(),
        remote_host: host.into(),
        remote_port: remote.into(),
        ..TunnelDraft::default()
    };
    let good = draft(" 5433 ", "localhost", "5432").check().unwrap();
    assert_eq!((good.local_port, good.remote_port), (5433, 5432));
    assert_eq!(good.name, "localhost:5432");
    assert_eq!(draft("1", "[::1]", "2").check().unwrap().remote_host, "::1");
    for bad in ["", "0", "65536", "-1", "80a"] {
        let problems = draft(bad, "localhost", bad).check().unwrap_err();
        assert!(
            problems.local_port.is_some() && problems.remote_port.is_some(),
            "{bad}"
        );
    }
    for bad in ["", "a b", "host:5432", "http://x", "me@host"] {
        let problems = draft("1", bad, "2").check().unwrap_err();
        assert!(problems.remote_host.is_some(), "{bad}");
    }
    let mut homeless = draft("1", "localhost", "2");
    homeless.host_id = None;
    assert!(homeless.check().unwrap_err().host.is_some());

    let tunnel = |remote_port| Tunnel {
        remote_port,
        ..good.clone()
    };
    assert_eq!(browser_url(&tunnel(5432), 5433), None);
    assert_eq!(
        browser_url(&tunnel(8080), 9000).as_deref(),
        Some("http://127.0.0.1:9000")
    );
    assert_eq!(
        browser_url(&tunnel(443), 9000).as_deref(),
        Some("https://127.0.0.1:9000")
    );

    let dir = tempfile::tempdir().unwrap();
    let mut store = store(dir.path());
    assert_eq!(host_removal_note(&store, "web"), None);
    store.tunnels.push(Tunnel {
        name: "База".into(),
        ..good
    });
    assert_eq!(
        host_removal_note(&store, "web").unwrap(),
        "Туннель «База» тоже удалится."
    );
    let mut behind = Host::new("inner", "10.0.0.2");
    behind.via = Some("web".into());
    store.hosts.push(behind);
    assert_eq!(
        host_removal_note(&store, "web").unwrap(),
        "Туннель «База» тоже удалится. Через него подключается «inner»: там придётся выбрать \
         другой сервер."
    );
}

// ----- shared UI helpers -----

fn init(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::init(cx);
    });
}

#[track_caller]
fn wait(cx: &mut TestAppContext, what: &str, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().advance_clock(Duration::from_millis(50));
    }
}

fn in_window<R>(
    cx: &mut TestAppContext,
    window: WindowHandle<Root>,
    run: impl FnOnce(&mut Window, &mut App) -> R,
) -> R {
    cx.update_window(window.into(), |_, window, cx| run(window, cx))
        .unwrap()
}

fn click(cx: &mut TestAppContext, window: WindowHandle<Root>, id: &str) {
    let id = SharedString::from(id.to_string());
    in_window(cx, window, |window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    });
    cx.run_until_parked();
}

fn press(cx: &mut TestAppContext, window: WindowHandle<Root>, keys: &str) {
    in_window(cx, window, |window, cx| {
        window.render_frame(cx);
        window.press(keys, cx);
    });
    cx.run_until_parked();
}

fn replace(cx: &mut TestAppContext, window: WindowHandle<Root>, text: &str) {
    let secondary = if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    };
    press(cx, window, secondary);
    press(cx, window, "backspace");
    in_window(cx, window, |window, cx| {
        window.render_frame(cx);
        window.input(text, cx);
    });
    cx.run_until_parked();
}

fn shown(cx: &mut TestAppContext, window: WindowHandle<Root>, id: &str) -> bool {
    let id = SharedString::from(id.to_string());
    in_window(cx, window, |window, cx| {
        window.render_frame(cx);
        window.try_find(id).is_some()
    })
}

fn label(cx: &mut TestAppContext, window: WindowHandle<Root>, id: &str) -> String {
    let id = SharedString::from(id.to_string());
    in_window(cx, window, |window, cx| {
        window.render_frame(cx);
        window.find(id).label().unwrap_or_default().to_string()
    })
}

/// Answers the question on screen and waits until it has gone.
fn answer(cx: &mut TestAppContext, window: WindowHandle<Root>, button: &str) {
    click(cx, window, button);
    wait(cx, "the question to close", |cx| !shown(cx, window, button));
}

// ----- snippets -----

/// The application's part: applies changes to the store and hands it back.
struct Lists {
    window: WindowHandle<Root>,
    view: Entity<Snippets>,
    store: Rc<RefCell<Store>>,
    events: Rc<RefCell<Vec<SnippetEvent>>>,
    _dir: tempfile::TempDir,
}

fn open_snippets(cx: &mut TestAppContext, view: SnippetView) -> Lists {
    init(cx);
    let dir = tempfile::tempdir().unwrap();
    let store = Rc::new(RefCell::new(store(dir.path())));
    let data = store.clone();
    let mut entity = None;
    let window = cx.open_window(
        size(px(310.), px(620.)),
        |window, cx: &mut Context<Root>| {
            let view = cx.new(|cx| Snippets::new(view, &data.borrow(), window, cx));
            entity = Some(view.clone());
            Root::new(view, window, cx)
        },
    );
    let view = entity.unwrap();
    let events = Rc::new(RefCell::new(Vec::new()));
    let (seen, data) = (events.clone(), store.clone());
    cx.update(|cx| {
        cx.subscribe(&view, move |view, event: &SnippetEvent, cx| {
            seen.borrow_mut().push(event.clone());
            if let SnippetEvent::Change(change) = event {
                change.apply(&mut data.borrow_mut());
                view.update(cx, |view, cx| view.set_data(&data.borrow(), cx));
            }
        })
        .detach()
    });
    Lists {
        window,
        view,
        store,
        events,
        _dir: dir,
    }
}

/// The window's store with a snippet that has variables added to a host.
fn with_variables(lists: &Lists, cx: &mut TestAppContext, host: usize) {
    let mut store = lists.store.borrow_mut();
    store.hosts[host].snippets.push(snippet(
        "tail",
        "Логи контейнера",
        "docker logs --tail {{строк:200}} {{контейнер}}",
    ));
    cx.update(|cx| lists.view.update(cx, |view, cx| view.set_data(&store, cx)));
}

fn result(cx: &mut TestAppContext, lists: &Lists) -> String {
    label(cx, lists.window, "snippet-result")
}

fn type_in(cx: &mut TestAppContext, lists: &Lists, text: &str) {
    replace(cx, lists.window, text);
}

fn pasted(host: &str, text: &str) -> SnippetEvent {
    SnippetEvent::Paste {
        host_id: host.into(),
        text: text.into(),
        multiline: false,
    }
}

#[gpui_kit::test]
fn variables_are_asked_in_the_row_before_anything_is_sent(cx: &mut TestAppContext) {
    let lists = open_snippets(cx, SnippetView::Session("web".into()));
    with_variables(&lists, cx, 0);

    // Nothing goes to the terminal yet, and an empty value sends nothing.
    click(cx, lists.window, "snippet-body:tail");
    assert!(shown(cx, lists.window, "snippet-fill"));
    assert_eq!(result(cx, &lists), "docker logs --tail 200 контейнер");
    press(cx, lists.window, "enter");
    click(cx, lists.window, "snippet-fill-run");
    click(cx, lists.window, "snippet-fill-paste");
    assert!(lists.events.borrow().is_empty());

    // The field without a default has the keys; Enter does what was asked for.
    type_in(cx, &lists, "shop api");
    assert_eq!(result(cx, &lists), "docker logs --tail 200 shop api");
    press(cx, lists.window, "enter");
    assert!(!shown(cx, lists.window, "snippet-fill"));
    assert_eq!(
        *lists.events.borrow(),
        [pasted("web", "docker logs --tail 200 shop api")]
    );

    // The values are still there; ▷ makes Enter run.
    lists.events.borrow_mut().clear();
    click(cx, lists.window, "snippet-run:tail");
    assert_eq!(result(cx, &lists), "docker logs --tail 200 shop api");
    press(cx, lists.window, "enter");
    assert_eq!(
        *lists.events.borrow(),
        [SnippetEvent::Run {
            host_id: "web".into(),
            command: "docker logs --tail 200 shop api".into(),
        }]
    );

    // Either button does its own thing; Esc sends nothing.
    lists.events.borrow_mut().clear();
    click(cx, lists.window, "snippet-run:tail");
    click(cx, lists.window, "snippet-fill-paste");
    click(cx, lists.window, "snippet-body:tail");
    press(cx, lists.window, "escape");
    assert!(!shown(cx, lists.window, "snippet-fill"));
    assert_eq!(
        *lists.events.borrow(),
        [
            pasted("web", "docker logs --tail 200 shop api"),
            SnippetEvent::Dismissed
        ]
    );
}

#[gpui_kit::test]
fn a_value_with_a_line_break_is_turned_away(cx: &mut TestAppContext) {
    let lists = open_snippets(cx, SnippetView::Session("web".into()));
    with_variables(&lists, cx, 0);
    click(cx, lists.window, "snippet-body:tail");
    let paste = if cfg!(target_os = "macos") {
        "cmd-v"
    } else {
        "ctrl-v"
    };
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("a\nreboot".into()));
    press(cx, lists.window, paste);
    assert!(shown(cx, lists.window, "snippet-fill-refused"));
    assert_eq!(result(cx, &lists), "docker logs --tail 200 контейнер");

    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("shop-api".into()));
    press(cx, lists.window, paste);
    assert!(!shown(cx, lists.window, "snippet-fill-refused"));
    assert_eq!(result(cx, &lists), "docker logs --tail 200 shop-api");
}

#[gpui_kit::test]
fn one_snippet_is_filled_at_a_time_and_an_edit_closes_it(cx: &mut TestAppContext) {
    let lists = open_snippets(cx, SnippetView::Session("web".into()));
    with_variables(&lists, cx, 0);
    lists.store.borrow_mut().shared_snippets.push(snippet(
        "ping",
        "Пинг",
        "ping {{куда:127.0.0.1}}",
    ));
    cx.update(|cx| {
        lists
            .view
            .update(cx, |view, cx| view.set_data(&lists.store.borrow(), cx))
    });
    click(cx, lists.window, "snippet-body:tail");
    click(cx, lists.window, "snippet-run:ping");
    assert!(shown(cx, lists.window, "snippet:tail"));
    assert!(!shown(cx, lists.window, "snippet:ping"));
    assert_eq!(result(cx, &lists), "ping 127.0.0.1");

    // The command changed under the fields: they are for another one.
    lists.store.borrow_mut().shared_snippets[1].command = "ping -c1 {{куда}}".into();
    cx.update(|cx| {
        lists
            .view
            .update(cx, |view, cx| view.set_data(&lists.store.borrow(), cx))
    });
    assert!(!shown(cx, lists.window, "snippet-fill"));
    assert!(lists.events.borrow().is_empty());
}

#[gpui_kit::test]
fn production_is_asked_about_the_finished_command(cx: &mut TestAppContext) {
    let lists = open_snippets(cx, SnippetView::Session("db".into()));
    with_variables(&lists, cx, 1);
    click(cx, lists.window, "snippet-run:tail");
    type_in(cx, &lists, "shop-db");
    press(cx, lists.window, "enter");
    assert_eq!(
        label(cx, lists.window, "snippet-confirm-command"),
        "docker logs --tail 200 shop-db"
    );
    answer(cx, lists.window, "cancel");
    assert!(lists.events.borrow().is_empty());
    assert!(shown(cx, lists.window, "snippet-fill"));

    click(cx, lists.window, "snippet-fill-run");
    answer(cx, lists.window, "snippet-run");
    assert!(!shown(cx, lists.window, "snippet-fill"));
    assert_eq!(
        *lists.events.borrow(),
        [SnippetEvent::Run {
            host_id: "db".into(),
            command: "docker logs --tail 200 shop-db".into(),
        }]
    );
}

#[gpui_kit::test]
fn the_form_tells_what_will_be_asked(cx: &mut TestAppContext) {
    let lists = open_snippets(cx, SnippetView::HostTab("web".into()));
    with_variables(&lists, cx, 0);
    click(cx, lists.window, "snippet-edit:logs");
    assert!(!shown(cx, lists.window, "snippet-form-asks"));
    press(cx, lists.window, "escape");
    click(cx, lists.window, "snippet-edit:tail");
    assert_eq!(
        label(cx, lists.window, "snippet-form-asks"),
        "Перед запуском Boxfish спросит: строк, контейнер"
    );
}

#[gpui_kit::test]
fn a_click_pastes_and_the_triangle_runs(cx: &mut TestAppContext) {
    let lists = open_snippets(cx, SnippetView::Session("web".into()));
    click(cx, lists.window, "snippet-body:pull");
    click(cx, lists.window, "snippet-run:df");
    assert_eq!(
        *lists.events.borrow(),
        [
            SnippetEvent::Paste {
                host_id: "web".into(),
                text: "cd /srv\ngit pull".into(),
                multiline: true,
            },
            SnippetEvent::Run {
                host_id: "web".into(),
                command: "df -h".into(),
            },
        ]
    );
}

#[gpui_kit::test]
fn running_on_production_shows_the_command_and_asks(cx: &mut TestAppContext) {
    let lists = open_snippets(cx, SnippetView::Session("db".into()));
    click(cx, lists.window, "snippet-run:size");
    assert_eq!(
        label(cx, lists.window, "snippet-confirm-command"),
        "psql -c '\\l+'"
    );
    // The focus is on "Отмена": Enter runs nothing.
    press(cx, lists.window, "enter");
    wait(cx, "the question to close", |cx| {
        !shown(cx, lists.window, "snippet-run")
    });
    assert!(lists.events.borrow().is_empty());

    click(cx, lists.window, "snippet-run:size");
    answer(cx, lists.window, "snippet-run");
    assert_eq!(
        *lists.events.borrow(),
        [SnippetEvent::Run {
            host_id: "db".into(),
            command: "psql -c '\\l+'".into(),
        }]
    );
}

#[gpui_kit::test]
fn snippets_are_added_changed_and_deleted(cx: &mut TestAppContext) {
    let lists = open_snippets(cx, SnippetView::HostTab("web".into()));
    click(cx, lists.window, "snippet-add:web");
    // An empty command is refused.
    click(cx, lists.window, "snippet-ok");
    assert!(shown(cx, lists.window, "snippet-form-missing"));
    replace(cx, lists.window, "uptime");
    click(cx, lists.window, "snippet-ok");
    let added = lists.store.borrow().hosts[0].snippets[2].clone();
    assert_eq!(
        (added.name.as_str(), added.command.as_str()),
        ("uptime", "uptime")
    );

    click(cx, lists.window, "snippet-edit:logs");
    replace(cx, lists.window, "tail -n 100 app.log");
    click(cx, lists.window, "snippet-shared");
    click(cx, lists.window, "snippet-ok");
    assert_eq!(ids(&lists.store.borrow().shared_snippets), ["df", "logs"]);
    assert_eq!(
        lists.store.borrow().shared_snippets[1].command,
        "tail -n 100 app.log"
    );

    click(cx, lists.window, "snippet-x:pull");
    answer(cx, lists.window, "cancel");
    assert_eq!(lists.store.borrow().hosts[0].snippets.len(), 2);
    click(cx, lists.window, "snippet-x:pull");
    answer(cx, lists.window, "snippet-delete");
    assert_eq!(
        ids(&lists.store.borrow().hosts[0].snippets),
        [added.id.as_str()]
    );

    click(cx, lists.window, "snippet-add:web");
    press(cx, lists.window, "escape");
    assert!(!shown(cx, lists.window, "snippet-form"));
}

fn drag(cx: &mut TestAppContext, window: WindowHandle<Root>, from: &str, to: &str) {
    let center = |cx: &mut TestAppContext, id: &str| {
        let id = SharedString::from(id.to_string());
        in_window(cx, window, |window, cx| {
            window.render_frame(cx);
            window.find(id).bounds().center()
        })
    };
    let (from, to) = (center(cx, from), center(cx, to));
    let mut visual = VisualTestContext::from_window(window.into(), cx);
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
}

#[gpui_kit::test]
fn dragging_reorders_and_moves_to_the_shared_ones(cx: &mut TestAppContext) {
    let lists = open_snippets(cx, SnippetView::HostTab("web".into()));
    drag(cx, lists.window, "snippet:pull", "snippet:logs");
    assert_eq!(
        ids(&lists.store.borrow().hosts[0].snippets),
        ["pull", "logs"]
    );
    drag(cx, lists.window, "snippet:logs", "snippet-group:shared");
    assert_eq!(ids(&lists.store.borrow().shared_snippets), ["df", "logs"]);
    drag(cx, lists.window, "snippet:df", "snippet:pull");
    assert_eq!(ids(&lists.store.borrow().hosts[0].snippets), ["df", "pull"]);
    // Dragging is not a click.
    assert!(
        lists
            .events
            .borrow()
            .iter()
            .all(|e| matches!(e, SnippetEvent::Change(_)))
    );
}

#[gpui_kit::test]
fn the_page_groups_by_host_and_searches(cx: &mut TestAppContext) {
    let lists = open_snippets(cx, SnippetView::Page);
    for id in ["snippet:logs", "snippet:size", "snippet:df"] {
        assert!(shown(cx, lists.window, id), "{id}");
    }
    click(cx, lists.window, "snippets-new");
    replace(cx, lists.window, "who");
    click(cx, lists.window, "snippet-ok");
    assert_eq!(lists.store.borrow().shared_snippets.len(), 2);

    lists.store.borrow_mut().hosts.clear();
    lists.store.borrow_mut().shared_snippets.clear();
    lists
        .view
        .update(cx, |view, cx| view.set_data(&lists.store.borrow(), cx));
    assert!(shown(cx, lists.window, "snippets-nothing"));
}

// ----- tunnels -----

enum Answer {
    Session(Session),
    Fails(&'static str),
    Never,
}

struct Fake(RefCell<Answer>);

impl Connector for Fake {
    fn connect(&self, _: &Host, _: &mut Window, cx: &mut App) -> Task<Result<Session, String>> {
        match &*self.0.borrow() {
            Answer::Session(session) => Task::ready(Ok(session.clone())),
            Answer::Fails(message) => Task::ready(Err(message.to_string())),
            Answer::Never => cx.background_spawn(std::future::pending()),
        }
    }
}

struct Bench {
    server: TestServer,
    session: Session,
    window: WindowHandle<Root>,
    tunnels: Entity<Tunnels>,
    connector: Rc<Fake>,
    store: Rc<RefCell<Store>>,
    dir: tempfile::TempDir,
}

fn connect(server: &TestServer, dir: &std::path::Path) -> (Host, Session) {
    let known = dir.join("known_hosts");
    let key = server.state.options.host_keys[0].public_key();
    known_hosts::learn(&known, "127.0.0.1", server.port, key).unwrap();
    let mut host = Host::new("web", "127.0.0.1");
    host.id = "web".into();
    host.port = server.port;
    host.user = USER.into();
    host.auth = AuthMethod::Password;
    let options = ConnectOptions {
        password: Some("correct horse".into()),
        known_hosts: Some(known),
        ssh_dir: Some(dir.join("ssh")),
        use_agent: false,
        detect_os: false,
        ..ConnectOptions::default()
    };
    let mut connecting = ssh::connect(&host, options);
    let session = loop {
        match connecting.events.recv_blocking() {
            Some(ConnectEvent::Connected(connected)) => break connected.session,
            Some(ConnectEvent::Failed(error)) => panic!("{error}"),
            Some(_) => {}
            None => panic!("the connection ended without a result"),
        }
    };
    (host, session)
}

/// A port for a tunnel to open later. It is below those the system hands out,
/// where the other tests would get it in the meantime.
fn free_port() -> u16 {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let start = 20_000 + (std::process::id() % 1_000) as u16 * 20;
    loop {
        let port = start + NEXT.fetch_add(1, Ordering::SeqCst);
        if TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
}

fn echo_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for socket in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let (mut reader, mut writer) = (socket.try_clone().unwrap(), socket);
                let _ = std::io::copy(&mut reader, &mut writer);
            });
        }
    });
    port
}

fn open_tunnels(cx: &mut TestAppContext, tunnels: Vec<Tunnel>) -> Bench {
    init(cx);
    let server = TestServer::start(ServerOptions::default());
    let dir = tempfile::tempdir().unwrap();
    let (host, session) = connect(&server, dir.path());
    let (mut store, _) = Store::open(dir.path().join("data")).unwrap();
    store.hosts = vec![host];
    store.tunnels = tunnels;
    let store = Rc::new(RefCell::new(store));
    let connector = Rc::new(Fake(RefCell::new(Answer::Session(session.clone()))));
    let (data, hand_out) = (store.clone(), connector.clone());
    let mut entities = None;
    let window = cx.open_window(
        size(px(800.), px(620.)),
        |window, cx: &mut Context<Root>| {
            let tunnels = cx.new(|cx| Tunnels::new(hand_out, &data.borrow(), cx));
            let page = cx.new(|cx| TunnelsPage::new(tunnels.clone(), cx));
            entities = Some((tunnels, page.clone()));
            Root::new(page, window, cx)
        },
    );
    let (tunnels, page) = entities.unwrap();
    let (data, model) = (store.clone(), tunnels.clone());
    cx.update(|cx| {
        cx.subscribe(&page, move |_, event: &TunnelsEvent, cx| {
            let TunnelsEvent::Change(change) = event;
            change.apply(&mut data.borrow_mut());
            model.update(cx, |model, cx| model.set_data(&data.borrow(), cx));
        })
        .detach()
    });
    Bench {
        server,
        session,
        window,
        tunnels,
        connector,
        store,
        dir,
    }
}

fn tunnel(id: &str, local_port: u16, remote_port: u16) -> Tunnel {
    Tunnel {
        id: id.into(),
        name: format!("Туннель {id}"),
        host_id: "web".into(),
        local_port,
        remote_host: "127.0.0.1".into(),
        remote_port,
        autostart: false,
    }
}

impl Bench {
    fn state(&self, cx: &mut TestAppContext, id: &str) -> TunnelState {
        self.tunnels.read_with(cx, |t, _| t.state(id))
    }

    fn working(&self, cx: &mut TestAppContext, id: &str) {
        wait(cx, "the tunnel", |cx| {
            matches!(self.state(cx, id), TunnelState::Working { .. })
        });
    }

    fn failed(&self, cx: &mut TestAppContext, id: &str) -> String {
        wait(cx, "the error", |cx| {
            matches!(self.state(cx, id), TunnelState::Failed(_))
        });
        label(cx, self.window, &format!("tunnel-error:{id}"))
    }
}

/// Sends bytes through the tunnel and expects them back.
fn echoes(port: u16) -> bool {
    let Ok(mut socket) = TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reply = [0; 4];
    socket.write_all(b"ping").is_ok() && socket.read_exact(&mut reply).is_ok() && reply == *b"ping"
}

#[gpui_kit::test]
fn the_switch_opens_the_port_and_closes_it(cx: &mut TestAppContext) {
    let (port, echo) = (free_port(), echo_server());
    let bench = open_tunnels(cx, vec![tunnel("a", port, echo)]);
    assert_eq!(label(cx, bench.window, "tunnel-state:a"), "Выключен");
    click(cx, bench.window, "tunnel-switch:a");
    bench.working(cx, "a");
    assert_eq!(label(cx, bench.window, "tunnel-state:a"), "Работает");
    assert!(echoes(port));

    click(cx, bench.window, "tunnel-copy:a");
    let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(copied, Some(format!("127.0.0.1:{port}")));

    click(cx, bench.window, "tunnel-switch:a");
    assert_eq!(bench.state(cx, "a"), TunnelState::Off);
    wait(cx, "the port to be free", |_| {
        TcpListener::bind(("127.0.0.1", port)).is_ok()
    });
}

#[gpui_kit::test]
fn a_taken_port_and_a_lost_connection_are_shown(cx: &mut TestAppContext) {
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let busy = taken.local_addr().unwrap().port();
    let (port, echo) = (free_port(), echo_server());
    let bench = open_tunnels(cx, vec![tunnel("a", busy, echo), tunnel("b", port, echo)]);
    click(cx, bench.window, "tunnel-switch:a");
    assert_eq!(
        bench.failed(cx, "a"),
        format!("Порт {busy} на этом компьютере уже занят")
    );

    click(cx, bench.window, "tunnel-switch:b");
    bench.working(cx, "b");
    bench.server.state.kill_connections();
    assert!(bench.failed(cx, "b").starts_with("Соединение разорвано"));
    assert_eq!(label(cx, bench.window, "tunnel-state:b"), "Ошибка");
}

#[gpui_kit::test]
fn closing_the_session_on_purpose_just_turns_off(cx: &mut TestAppContext) {
    let bench = open_tunnels(cx, vec![tunnel("a", free_port(), echo_server())]);
    click(cx, bench.window, "tunnel-switch:a");
    bench.working(cx, "a");
    bench.session.disconnect();
    wait(cx, "the tunnel to go off", |cx| {
        bench.state(cx, "a") == TunnelState::Off
    });
}

#[gpui_kit::test]
fn connector_errors_and_a_wrong_server_are_reported(cx: &mut TestAppContext) {
    let bench = open_tunnels(cx, vec![tunnel("a", free_port(), echo_server())]);
    *bench.connector.0.borrow_mut() = Answer::Never;
    click(cx, bench.window, "tunnel-switch:a");
    assert_eq!(label(cx, bench.window, "tunnel-state:a"), "Подключается…");
    click(cx, bench.window, "tunnel-switch:a");
    assert_eq!(bench.state(cx, "a"), TunnelState::Off);

    *bench.connector.0.borrow_mut() = Answer::Fails("Вход отменён");
    click(cx, bench.window, "tunnel-switch:a");
    assert_eq!(bench.failed(cx, "a"), "Вход отменён");

    // The host was edited while the old connection stayed open.
    bench.store.borrow_mut().hosts[0].address = "elsewhere.example".into();
    *bench.connector.0.borrow_mut() = Answer::Session(bench.session.clone());
    bench
        .tunnels
        .update(cx, |t, cx| t.set_data(&bench.store.borrow(), cx));
    click(cx, bench.window, "tunnel-switch:a");
    assert!(bench.failed(cx, "a").contains("другой сервер"));
}

#[gpui_kit::test]
fn autostart_waits_for_a_connection_to_the_host(cx: &mut TestAppContext) {
    let (port, echo) = (free_port(), echo_server());
    let mut auto = tunnel("a", port, echo);
    auto.autostart = true;
    let bench = open_tunnels(cx, vec![auto, tunnel("b", free_port(), echo)]);
    cx.run_until_parked();
    assert_eq!(bench.state(cx, "a"), TunnelState::Off, "nothing by itself");
    let (_, session) = connect(&bench.server, bench.dir.path());
    bench
        .tunnels
        .update(cx, |t, cx| t.host_connected(&session, cx));
    bench.working(cx, "a");
    assert_eq!(bench.state(cx, "b"), TunnelState::Off);
    assert!(echoes(port));
}

#[gpui_kit::test]
fn the_form_adds_edits_and_the_cross_deletes(cx: &mut TestAppContext) {
    let echo = echo_server();
    let bench = open_tunnels(cx, Vec::new());
    assert!(shown(cx, bench.window, "tunnels-empty"));
    click(cx, bench.window, "tunnels-new");
    replace(cx, bench.window, "Панель");
    click(cx, bench.window, "tunnel-ok");
    // Both ports are missing; the form stays.
    assert!(shown(cx, bench.window, "tunnel-form"));
    assert!(bench.store.borrow().tunnels.is_empty());
    press(cx, bench.window, "tab");
    press(cx, bench.window, "tab");
    press(cx, bench.window, "escape");
    assert!(!shown(cx, bench.window, "tunnel-form"));

    let port = free_port();
    bench.store.borrow_mut().tunnels = vec![tunnel("a", port, echo)];
    bench
        .tunnels
        .update(cx, |t, cx| t.set_data(&bench.store.borrow(), cx));
    click(cx, bench.window, "tunnel-switch:a");
    bench.working(cx, "a");
    // A new name leaves a running tunnel alone.
    click(cx, bench.window, "tunnel-edit:a");
    replace(cx, bench.window, "Другое имя");
    click(cx, bench.window, "tunnel-ok");
    assert_eq!(bench.store.borrow().tunnels[0].name, "Другое имя");
    assert!(matches!(bench.state(cx, "a"), TunnelState::Working { .. }));

    click(cx, bench.window, "tunnel-x:a");
    answer(cx, bench.window, "tunnel-delete");
    assert!(bench.store.borrow().tunnels.is_empty());
    wait(cx, "the port to be free", |_| {
        TcpListener::bind(("127.0.0.1", port)).is_ok()
    });
}

#[gpui_kit::test]
fn a_web_port_opens_in_the_browser(cx: &mut TestAppContext) {
    // 8080 is only the number shown to the person; nothing listens there.
    let port = free_port();
    let bench = open_tunnels(cx, vec![tunnel("a", port, 8080)]);
    click(cx, bench.window, "tunnel-switch:a");
    bench.working(cx, "a");
    click(cx, bench.window, "tunnel-local:a");
    assert_eq!(cx.opened_url(), Some(format!("http://127.0.0.1:{port}")));
}
