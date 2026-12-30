//! UI tests of the shortcuts a person changes and of the terminal settings.

use crate::{
    session_tests::{
        common::{ServerOptions, TestServer},
        connect, log_in, screen, see, server_host, tabs, type_line, wait, wait_live,
    },
    tests::{Opened, host, keys, open},
};
use boxfish_core::store::{Cursor, RightClick};
use boxfish_terminal::{CursorShape, TerminalOptions};
use gpui_kit::{ClipboardItem, TestAppContext, test::TestWindowExt as _};
use std::time::Duration;

fn click(opened: &Opened, cx: &mut TestAppContext, id: &'static str) {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    });
    settle(cx);
}

fn press(opened: &Opened, cx: &mut TestAppContext, key: &str) {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.press(key, cx);
    });
    cx.run_until_parked();
}

fn settle(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
}

fn label(opened: &Opened, cx: &mut TestAppContext, id: &'static str) -> Option<String> {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        Some(window.try_find(id)?.label()?.to_string())
    })
}

fn shown(opened: &Opened, cx: &mut TestAppContext, id: &'static str) -> bool {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.try_find(id).is_some()
    })
}

/// Whether the quick picker opens at this key; closes it again.
fn picks(opened: &Opened, cx: &mut TestAppContext, key: &str) -> bool {
    press(opened, cx, key);
    let open = opened.read(cx, |app| app.switcher.is_some());
    if open {
        press(opened, cx, "escape");
        assert!(opened.read(cx, |app| app.switcher.is_none()));
    }
    open
}

fn open_keys(cx: &mut TestAppContext) -> Opened {
    let opened = open(cx, vec![host("shop", "Магазин", "shop.example.com", "")]);
    // Every row fits, so that a click reaches it.
    cx.simulate_window_resize(
        opened.window.into(),
        gpui_kit::size(gpui_kit::px(1180.), gpui_kit::px(1900.)),
    );
    click(&opened, cx, "nav-settings");
    click(&opened, cx, "section-keys");
    opened
}

#[gpui_kit::test]
fn a_shortcut_is_changed_kept_and_put_back(cx: &mut TestAppContext) {
    let opened = open_keys(cx);
    let usual = Some(keys("Cmd+K", "Ctrl+Shift+K  Ctrl+K").to_string());
    assert_eq!(label(&opened, cx, "key-quick_open"), usual);
    assert!(!shown(&opened, cx, "keys-reset-all"));

    click(&opened, cx, "key-quick_open");
    assert!(shown(&opened, cx, "key-listening"));
    press(&opened, cx, "ctrl-j");
    // Held down, the keys repeat: that is not yet a command.
    press(&opened, cx, "ctrl-j");
    assert!(opened.read(cx, |app| app.switcher.is_none()));
    settle(cx);
    assert!(!opened.read(cx, |app| app.listens_for_keys()));
    assert_eq!(
        label(&opened, cx, "key-quick_open").as_deref(),
        Some("Ctrl+J")
    );
    assert!(opened.saved(cx, "settings.json").contains("\"ctrl-j\""));
    assert!(picks(&opened, cx, "ctrl-j"));
    assert!(!picks(&opened, cx, keys("cmd-k", "ctrl-k")));
    assert!(!picks(&opened, cx, keys("cmd-k", "ctrl-shift-k")));
    // The button in the title bar tells the new keys.
    assert_eq!(
        label(&opened, cx, "new-tab").as_deref(),
        Some("Новое подключение, Ctrl+J")
    );

    // Switched off, then put back.
    click(&opened, cx, "key-off-quick_open");
    assert_eq!(label(&opened, cx, "key-quick_open").as_deref(), Some("Нет"));
    assert!(!picks(&opened, cx, "ctrl-j"));
    assert_eq!(
        label(&opened, cx, "new-tab").as_deref(),
        Some("Новое подключение")
    );
    click(&opened, cx, "key-reset-quick_open");
    assert_eq!(label(&opened, cx, "key-quick_open"), usual);
    assert!(picks(&opened, cx, keys("cmd-k", "ctrl-k")));
    assert!(opened.read(cx, |app| {
        let store = app.store.as_ref().unwrap();
        store.settings.shortcuts.is_empty()
    }));
}

#[gpui_kit::test]
fn wrong_and_taken_keys_are_explained(cx: &mut TestAppContext) {
    let opened = open_keys(cx);
    click(&opened, cx, "key-quick_open");
    let needed = keys("Cmd, Ctrl или Option", "Ctrl или Alt");
    for (typed, why) in [
        ("j", needed),
        ("shift-j", needed),
        ("enter", needed),
        (keys("cmd-v", "ctrl-v"), "полям ввода"),
        (keys("cmd-s", "ctrl-s"), "полям ввода"),
        ("f2", "полям ввода"),
        (
            keys("cmd-q", "alt-f4"),
            keys("занимает система", "закрывает окно"),
        ),
        ("ctrl-insert", "всегда копирует"),
    ] {
        press(&opened, cx, typed);
        let note = label(&opened, cx, "key-note-quick_open").unwrap_or_default();
        assert!(note.contains(why), "{typed}: {note}");
        assert!(shown(&opened, cx, "key-listening"));
    }
    press(&opened, cx, "escape");
    assert!(!shown(&opened, cx, "key-listening"));

    // Keys of another command: refused first, then taken.
    for answer in ["key-cancel", "key-take"] {
        click(&opened, cx, "key-quick_open");
        press(&opened, cx, keys("cmd-shift-h", "ctrl-shift-h"));
        assert_eq!(
            label(&opened, cx, "key-note-quick_open").as_deref(),
            Some(keys(
                "Cmd+Shift+H уже занято: «Открыть список хостов»",
                "Ctrl+Shift+H уже занято: «Открыть список хостов»"
            ))
        );
        assert!(
            !opened
                .saved(cx, "settings.json")
                .contains(keys("cmd-shift-h", "ctrl-shift-h"))
        );
        click(&opened, cx, answer);
    }
    assert_eq!(
        label(&opened, cx, "key-quick_open").as_deref(),
        Some(keys("Cmd+Shift+H", "Ctrl+Shift+H"))
    );
    assert_eq!(label(&opened, cx, "key-show_hosts").as_deref(), Some("Нет"));
    assert!(picks(&opened, cx, keys("cmd-shift-h", "ctrl-shift-h")));
    // Putting the old keys back takes them away again, with the same question.
    click(&opened, cx, "key-reset-show_hosts");
    click(&opened, cx, "key-take");
    assert_eq!(
        label(&opened, cx, "key-show_hosts").as_deref(),
        Some(keys("Cmd+Shift+H", "Ctrl+Shift+H"))
    );
    assert_eq!(label(&opened, cx, "key-quick_open").as_deref(), Some("Нет"));
    click(&opened, cx, "keys-reset-all");
    assert!(!shown(&opened, cx, "keys-reset-all"));
    assert!(picks(&opened, cx, keys("cmd-k", "ctrl-k")));

    // One key may do one thing in a terminal and another outside.
    click(&opened, cx, "key-find");
    // On macOS input fields have Ctrl+F.
    press(&opened, cx, keys("ctrl-g", "ctrl-f"));
    settle(cx);
    assert_eq!(
        label(&opened, cx, "key-find").as_deref(),
        Some(keys("Ctrl+G", "Ctrl+F"))
    );
    assert!(
        label(&opened, cx, "key-note-find")
            .is_some_and(|note| note.contains("больше не уходит на сервер"))
    );

    // Another page forgets a change that was begun.
    click(&opened, cx, "key-copy");
    press(&opened, cx, "ctrl-c");
    settle(cx);
    assert_eq!(label(&opened, cx, "key-copy").as_deref(), Some("Ctrl+C"));
    click(&opened, cx, "key-paste");
    click(&opened, cx, "nav-hosts");
    assert!(!opened.read(cx, |app| app.listens_for_keys()));
}

#[gpui_kit::test]
fn the_list_of_shortcuts_is_searched(cx: &mut TestAppContext) {
    let opened = open_keys(cx);
    opened.replace_text(cx, "keys-search", "вкладк");
    assert!(shown(&opened, cx, "key-next_tab"));
    assert!(shown(&opened, cx, "key-go_to_tab"));
    assert!(!shown(&opened, cx, "key-copy"));
    opened.replace_text(cx, "keys-search", keys("cmd + c", "ctrl + shift + c"));
    assert!(shown(&opened, cx, "key-copy"));
    assert!(!shown(&opened, cx, "key-next_tab"));
    opened.replace_text(cx, "keys-search", "чайник");
    assert!(shown(&opened, cx, "keys-empty"));
}

#[gpui_kit::test]
fn the_smallest_window_has_room_for_the_settings(cx: &mut TestAppContext) {
    let opened = open(cx, Vec::new());
    let (width, height) = (gpui_kit::px(720.), gpui_kit::px(460.));
    cx.simulate_window_resize(opened.window.into(), gpui_kit::size(width, height));
    click(&opened, cx, "nav-settings");
    for (section, id) in [
        ("section-look", "theme-dracula"),
        ("section-terminal", "font-size"),
        ("section-keys", "key-quick_open"),
        ("section-agents", "agent-replies"),
        ("section-about", "about-version"),
    ] {
        click(&opened, cx, section);
        let bounds = opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find(section).selected(), Some(true));
            window.find(id).bounds()
        });
        assert!(bounds.right() <= width && bounds.left() > gpui_kit::px(198.));
    }
}

#[gpui_kit::test]
fn shortcuts_and_settings_work_in_a_terminal(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let opened = open(cx, vec![server_host("keys1", "Коробка", &server)]);
    connect(&opened, cx, "keys1");
    log_in(&opened, cx, 0);
    connect(&opened, cx, "keys1");
    wait_live(&opened, cx, 1);

    // By number, as far as there are tabs.
    press(&opened, cx, keys("cmd-1", "ctrl-1"));
    assert_eq!(tabs(&opened, cx), (2, Some(0)));
    press(&opened, cx, keys("cmd-2", "ctrl-2"));
    assert_eq!(tabs(&opened, cx), (2, Some(1)));
    press(&opened, cx, keys("cmd-9", "ctrl-9"));
    assert_eq!(tabs(&opened, cx), (2, Some(1)));
    press(&opened, cx, keys("cmd-shift-h", "ctrl-shift-h"));
    assert_eq!(tabs(&opened, cx), (2, None));
    press(&opened, cx, keys("cmd-1", "ctrl-1"));

    type_line(&opened, cx, "needle");
    wait(&opened, cx, "the echo", |opened, cx| {
        screen(opened, cx, 0).contains("needle")
    });
    let terminal = see(&opened, cx, 0, |tab| tab.terminal.clone());
    let selected =
        |cx: &mut TestAppContext| terminal.read_with(cx, |terminal, _| terminal.selection_text());
    let clipboard = |cx: &mut TestAppContext| cx.read_from_clipboard().and_then(|item| item.text());

    // The usual keys copy and drop the selection.
    press(&opened, cx, keys("cmd-a", "ctrl-shift-a"));
    assert!(selected(cx).is_some_and(|text| text.contains("needle")));
    press(&opened, cx, keys("cmd-c", "ctrl-shift-c"));
    assert_eq!(selected(cx), None);
    assert!(clipboard(cx).is_some_and(|text| text.contains("needle")));

    // Ctrl+C for copying, close on another key: an open terminal follows.
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| {
            let settings = &mut app.store.as_mut().unwrap().settings;
            let chosen = |keys: &str| {
                vec![boxfish_core::store::Shortcut {
                    keys: keys.into(),
                    outside_terminal: false,
                }]
            };
            settings.shortcuts.insert("copy".into(), chosen("ctrl-c"));
            settings.shortcuts.insert("close".into(), chosen("ctrl-q"));
            // Nonsense in the file does no harm.
            settings.shortcuts.insert("find".into(), chosen("hyper x"));
            settings.shortcuts.insert("juggle".into(), chosen("ctrl-u"));
            settings.cursor = Cursor::Beam;
            settings.cursor_blink = true;
            settings.scrollback = 1_000;
            settings.right_click = RightClick::Menu;
            settings.copy_on_select = true;
            crate::hotkeys::apply(&settings.shortcuts.clone(), cx);
            app.look_changed(window, cx);
        })
    });
    assert_eq!(
        terminal.read_with(cx, |terminal, _| terminal.options()),
        TerminalOptions {
            cursor: CursorShape::Beam,
            cursor_blink: true,
            scrollback: 1_000,
            copy_on_select: true,
            right_click_menu: true,
        }
    );
    press(&opened, cx, keys("cmd-a", "ctrl-shift-a"));
    cx.write_to_clipboard(ClipboardItem::new_string("old".into()));
    press(&opened, cx, "ctrl-c");
    assert_eq!(selected(cx), None);
    assert!(clipboard(cx).is_some_and(|text| text.contains("needle")));
    press(&opened, cx, keys("cmd-w", "ctrl-shift-w"));
    assert!(!shown(&opened, cx, "cancel"));
    press(&opened, cx, "ctrl-q");
    click(&opened, cx, "cancel");
    assert_eq!(tabs(&opened, cx).0, 2);

    // A double click selects a word, and it is copied at once.
    cx.write_to_clipboard(ClipboardItem::new_string("old".into()));
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        let at = gpui_kit::point(gpui_kit::px(24.), gpui_kit::px(20.));
        window.click_with_options(
            "terminal",
            gpui_kit::test::ClickOptions::new()
                .with_offset(at)
                .with_count(2),
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(clipboard(cx), selected(cx));
    assert_ne!(clipboard(cx).as_deref(), Some("old"));

    // The right button opens the menu and leaves the selection alone.
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.right_click("terminal", cx);
    });
    cx.run_until_parked();
    assert!(see(&opened, cx, 0, |tab| tab.menu_open()));
    assert!(selected(cx).is_some());
    press(&opened, cx, "escape");
    assert!(!see(&opened, cx, 0, |tab| tab.menu_open()));
    type_line(&opened, cx, "again");
    wait(&opened, cx, "typing after the menu", |opened, cx| {
        screen(opened, cx, 0).contains("again")
    });
}

/// GPUI writes the modifiers of pressed keys in one order, and the shortcuts
/// are compared as text.
#[gpui_kit::test]
fn the_usual_keys_are_written_as_gpui_writes_them(cx: &mut TestAppContext) {
    let os = cx.update(|cx| cx.platform_info().os);
    for (id, usual) in crate::hotkeys::usual_keys() {
        let written = gpui_kit::Keystroke::parse_with_os(usual, os).unwrap();
        assert_eq!(written.unparse(os), usual, "{id}");
    }
}

#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn every_ctrl_of_a_terminal_goes_to_the_server(cx: &mut TestAppContext) {
    use boxfish_terminal::{TermMode, encode_key};
    use gpui_kit::{Keystroke, Modifiers};
    let _ = cx;
    for letter in 'a'..='z' {
        for shift in [false, true] {
            let typed = Keystroke {
                modifiers: Modifiers {
                    control: true,
                    shift,
                    ..Default::default()
                },
                key: letter.to_string(),
                key_char: None,
            };
            let sent = encode_key(&typed, TermMode::empty());
            assert_eq!(sent, Some(vec![letter as u8 - b'a' + 1]), "{typed:?}");
        }
    }
    // The only one Boxfish keeps goes between the tabs.
    let ctrl: Vec<_> = crate::hotkeys::usual_keys()
        .filter(|(_, keys)| keys.contains("ctrl"))
        .collect();
    assert_eq!(
        ctrl,
        [("next_tab", "ctrl-tab"), ("previous_tab", "ctrl-shift-tab")]
    );
}

#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn cmd_q_asks_about_open_shells(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let opened = open(cx, vec![server_host("quit1", "Коробка", &server)]);
    connect(&opened, cx, "quit1");
    log_in(&opened, cx, 0);
    press(&opened, cx, "cmd-q");
    settle(cx);
    assert!(shown(&opened, cx, "ok"));
    click(&opened, cx, "cancel");
    assert_eq!(tabs(&opened, cx).0, 1);
    press(&opened, cx, "cmd-q");
    settle(cx);
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    });
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
}

#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn cmd_q_leaves_at_once_when_nothing_is_open(cx: &mut TestAppContext) {
    let opened = open(cx, Vec::new());
    press(&opened, cx, "cmd-q");
    assert!(cx.windows().is_empty());
}

/// The window buttons of macOS lie over the left end of the bar.
#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn the_tabs_leave_room_for_the_window_buttons(cx: &mut TestAppContext) {
    let hosts: Vec<_> = (0..12)
        .map(|at| host(&format!("h{at}"), "Хост с длинным названием", "", ""))
        .collect();
    let opened = open(cx, hosts);
    let width = gpui_kit::px(720.);
    cx.simulate_window_resize(
        opened.window.into(),
        gpui_kit::size(width, gpui_kit::px(460.)),
    );
    for at in 0..12 {
        connect(&opened, cx, &format!("h{at}"));
    }
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        assert!(window.find("home").bounds().left() >= gpui_kit::px(80.));
        // And a piece of the bar to drag the window by.
        assert!(window.find("new-tab").bounds().right() <= width - gpui_kit::px(100.));
    });
}
