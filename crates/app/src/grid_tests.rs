//! UI tests of several terminals on one tab, against an SSH server inside the
//! test process.

use crate::{
    session_tests::{
        common::{ServerOptions, TestServer},
        connect, log_in, screen, see, server_host, tab, tabs, type_line, wait, wait_live,
    },
    tests::{Opened, keys, open},
};
use boxfish_core::model::Environment;
use gpui_kit::{
    Bounds, Modifiers, MouseButton, Pixels, Point, TestAppContext, VisualTestContext, point, px,
    size, test::TestWindowExt as _,
};
use std::{sync::atomic::Ordering, time::Duration};

fn bounds(opened: &Opened, cx: &mut TestAppContext, id: &'static str) -> Bounds<Pixels> {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.find(id).bounds()
    })
}

fn shown(opened: &Opened, cx: &mut TestAppContext, id: &'static str) -> bool {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.try_find(id).is_some()
    })
}

fn press(opened: &Opened, cx: &mut TestAppContext, key: &str) {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.press(key, cx);
    });
    cx.run_until_parked();
}

fn click(opened: &Opened, cx: &mut TestAppContext, id: &'static str) {
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    });
    // A dialog gives the focus back a moment after it closes.
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
}

fn drag(opened: &Opened, cx: &mut TestAppContext, id: &'static str, to: Point<Pixels>) {
    let from = bounds(opened, cx, id).center();
    let mut visual = VisualTestContext::from_window(opened.window.into(), cx);
    visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    for at in [from + point(px(4.), px(4.)), to] {
        visual.simulate_mouse_move(at, MouseButton::Left, Modifiers::default());
    }
    visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
}

/// Types a line and waits until this terminal, and no other, shows it.
fn types_only_into(opened: &Opened, cx: &mut TestAppContext, at: usize, text: &str) {
    type_line(opened, cx, text);
    wait(opened, cx, text, |opened, cx| {
        screen(opened, cx, at).contains(text)
    });
    for other in (0..tabs(opened, cx).0).filter(|other| *other != at) {
        assert!(!screen(opened, cx, other).contains(text), "{other}");
    }
}

#[gpui_kit::test]
fn four_terminals_stand_on_one_tab(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let opened = open(cx, vec![server_host("grid1", "Коробка", &server)]);
    connect(&opened, cx, "grid1");
    log_in(&opened, cx, 0);
    assert!(!shown(&opened, cx, "tile-0"));

    // The key, then Enter: one more terminal of the same host, no questions.
    press(&opened, cx, keys("cmd-d", "ctrl-shift-d"));
    press(&opened, cx, "enter");
    assert_eq!(tabs(&opened, cx), (2, Some(1)));
    wait_live(&opened, cx, 1);
    assert_eq!(server.state.accepted.load(Ordering::SeqCst), 1);
    let (left, right) = (bounds(&opened, cx, "tile-0"), bounds(&opened, cx, "tile-1"));
    assert!(left.right() <= right.left());
    assert_eq!(left.top(), right.top());
    assert_eq!(left.size, right.size);
    types_only_into(&opened, cx, 1, "second");

    // The button does the same downwards; there is no third column.
    click(&opened, cx, "split-down");
    press(&opened, cx, "enter");
    wait_live(&opened, cx, 2);
    press(&opened, cx, keys("cmd-d", "ctrl-shift-d"));
    assert!(opened.read(cx, |app| app.switcher.is_none()));
    let (upper, lower) = (bounds(&opened, cx, "tile-1"), bounds(&opened, cx, "tile-2"));
    assert!(upper.bottom() <= lower.top());
    assert_eq!(upper.left(), lower.left());

    // A click and the arrows move between them, and the keyboard follows.
    click(&opened, cx, "tile-0");
    assert_eq!(tabs(&opened, cx), (3, Some(0)));
    types_only_into(&opened, cx, 0, "first");
    press(&opened, cx, keys("alt-cmd-right", "ctrl-alt-right"));
    press(&opened, cx, keys("alt-cmd-down", "ctrl-alt-down"));
    assert_eq!(tabs(&opened, cx), (3, Some(2)));
    types_only_into(&opened, cx, 2, "third");
    press(&opened, cx, keys("alt-cmd-left", "ctrl-alt-left"));
    press(&opened, cx, keys("cmd-shift-d", "ctrl-shift-e"));
    press(&opened, cx, "enter");
    // The new one stands after the others of the tab.
    assert_eq!(tabs(&opened, cx), (4, Some(3)));
    wait_live(&opened, cx, 3);
    let last = bounds(&opened, cx, "tile-3");
    assert_eq!(last.left(), bounds(&opened, cx, "tile-0").left());
    for split in [
        keys("cmd-d", "ctrl-shift-d"),
        keys("cmd-shift-d", "ctrl-shift-e"),
    ] {
        press(&opened, cx, split);
        assert!(opened.read(cx, |app| app.switcher.is_none()));
    }

    // The smallest window still shows all four with room to work.
    cx.simulate_window_resize(opened.window.into(), size(px(720.), px(460.)));
    for id in ["tile-0", "tile-1", "tile-2", "tile-3"] {
        let tile = bounds(&opened, cx, id);
        assert!(
            tile.right() <= px(720.) && tile.bottom() <= px(460.),
            "{id}"
        );
        assert!(tile.size.width > px(300.) && tile.size.height > px(150.));
    }

    // The whole tab closes with one question.
    click(&opened, cx, "tab-close-3");
    click(&opened, cx, "cancel");
    assert_eq!(tabs(&opened, cx).0, 4);
    click(&opened, cx, "tab-close-3");
    click(&opened, cx, "ok");
    assert_eq!(tabs(&opened, cx), (0, None));
    assert!(opened.read(cx, |app| app.grids.is_empty()));
}

#[gpui_kit::test]
fn dividers_tabs_and_closing(cx: &mut TestAppContext) {
    let server = TestServer::start(ServerOptions::default());
    let mut production = server_host("grid3", "Витрина", &server);
    production.set_environment(Environment::Production);
    let opened = open(
        cx,
        vec![server_host("grid2", "Коробка", &server), production],
    );
    connect(&opened, cx, "grid2");
    log_in(&opened, cx, 0);
    // A tab of its own, opened before the split.
    connect(&opened, cx, "grid2");
    wait_live(&opened, cx, 1);
    click(&opened, cx, "tab-0");

    // Another host beside: it has its own question, and typing goes there.
    press(&opened, cx, keys("cmd-d", "ctrl-shift-d"));
    click(&opened, cx, "pick-grid3");
    assert_eq!(tabs(&opened, cx), (3, Some(1)));
    assert_eq!(see(&opened, cx, 1, |tab| tab.host.name.clone()), "Витрина");
    crate::session_tests::type_password(&opened, cx, 1);

    // Two tabs in the strip, and Ctrl+Tab goes between them.
    assert_eq!(opened.read(cx, |app| app.strip()), [1, 2]);
    press(&opened, cx, "ctrl-tab");
    assert_eq!(tabs(&opened, cx), (3, Some(2)));
    assert!(!shown(&opened, cx, "tile-1"));
    // Back to the terminal that was worked in, not the first one.
    press(&opened, cx, "ctrl-tab");
    assert_eq!(tabs(&opened, cx), (3, Some(1)));

    // The divider moves within its limits, and the terminal takes the size.
    let cols = |opened: &Opened, cx: &mut TestAppContext| {
        tab(opened, cx, 0).read_with(cx, |tab, cx| tab.terminal.read(cx).size().0)
    };
    let before = cols(&opened, cx);
    drag(&opened, cx, "column-edge", point(px(826.), px(300.)));
    let left = bounds(&opened, cx, "tile-0").size.width;
    assert!((left - px(825.)).abs() < px(5.), "{left:?}");
    assert!(cols(&opened, cx) > before);
    drag(&opened, cx, "column-edge", point(px(3.), px(300.)));
    let left = bounds(&opened, cx, "tile-0").size.width;
    assert!((left - px(236.)).abs() < px(5.), "{left:?}");

    // The pane beside belongs to the terminal worked in.
    click(&opened, cx, "pane-snippets");
    assert!(shown(&opened, cx, "side-pane"));
    click(&opened, cx, "tile-0");
    assert!(!shown(&opened, cx, "side-pane"));

    // Closing one leaves the other alone on the tab, with the keyboard.
    press(&opened, cx, keys("cmd-w", "ctrl-shift-w"));
    click(&opened, cx, "ok");
    assert_eq!(tabs(&opened, cx), (2, Some(0)));
    assert_eq!(see(&opened, cx, 0, |tab| tab.host.name.clone()), "Витрина");
    assert!(!shown(&opened, cx, "tile-0"));
    assert!(opened.read(cx, |app| app.grids.is_empty()));
    types_only_into(&opened, cx, 0, "alone");
}
