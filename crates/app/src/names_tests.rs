//! Alike names in the host list are told apart in the narrowest window.

use crate::tests::{Opened, host, open_with};
use boxfish_core::model::{Environment, Host};
use boxfish_lang::{Here, Language};
use gpui_kit::{
    Bounds, Pixels, SharedString, TestAppContext, point, px, size, test::TestWindowExt as _,
};
use std::time::Duration;

const LANGUAGES: [Language; 2] = [Language::Russian, Language::English];
const ODD: &str = "Касса 🧾👩‍💻 у главного входа 🧾👩‍💻\nвторой этаж, зал номер два";

fn production(id: &str, name: &str, address: &str) -> Host {
    let mut host = host(id, name, address, "");
    host.environment = Environment::Production;
    host
}

fn hosts() -> Vec<Host> {
    vec![
        production(
            "one",
            "production-database-eu-1",
            "eu-1.database.example.com",
        ),
        production(
            "two",
            "production-database-eu-2",
            "eu-2.database.example.com",
        ),
        production(
            "till",
            "Касса",
            "a-very-long-address-of-the-till.shop.example.com",
        ),
        host("pi", "Малинка", "192.0.2.40", ""),
        production("odd", ODD, "192.0.2.41"),
    ]
}

/// What the name of a host reads in a narrow window, and where it and its
/// place in the list are.
fn shown(opened: &Opened, cx: &mut TestAppContext, id: &str) -> (String, Bounds<Pixels>) {
    let (name, item) = opened.in_window(cx, |window, cx| {
        window.refresh();
        window.render_frame(cx);
        let name = window.find(SharedString::from(format!("name-of-{id}")));
        let item = window.find(SharedString::from(format!("host-{id}")));
        (name.bounds(), item.bounds())
    });
    assert!(
        name.left() >= item.left() && name.right() <= item.right(),
        "{id}: {name:?} {item:?}"
    );
    let text = opened.read(cx, |app| app.host_names.borrow()[id].text());
    (text, name)
}

#[gpui_kit::test]
fn alike_hosts_are_told_apart_in_rows_and_cards(cx: &mut TestAppContext) {
    for cards in [false, true] {
        let opened = open_with(cx, hosts(), |settings| settings.host_cards = cards);
        cx.simulate_window_resize(opened.window.into(), size(px(720.), px(460.)));
        cx.run_until_parked();
        for language in LANGUAGES {
            let _language = Here::new(language);
            let [one, two, till, pi, odd] =
                ["one", "two", "till", "pi", "odd"].map(|id| shown(&opened, cx, id));
            let said = format!("cards {cards}: {one:?} {two:?} {odd:?}");
            assert!(one.0.ends_with("eu-1") && two.0.ends_with("eu-2"), "{said}");
            assert!(
                one.0.starts_with("prod") && two.0.starts_with("prod"),
                "{said}"
            );
            assert_eq!([till.0.as_str(), pi.0.as_str()], ["Касса", "Малинка"]);
            assert!(!odd.0.contains('\n') && odd.0.contains('…'), "{said}");
            assert_eq!(odd.1.size.height, pi.1.size.height, "one line: {said}");
        }
    }
}

#[gpui_kit::test]
fn a_tooltip_of_an_endless_name_stays_in_the_window(cx: &mut TestAppContext) {
    let endless = "очень-длинное-имя ".repeat(90);
    assert!(endless.chars().count() > 1500);
    for cards in [false, true] {
        let hosts = vec![production("endless", &endless, "192.0.2.42")];
        let opened = open_with(cx, hosts, |settings| settings.host_cards = cards);
        cx.simulate_window_resize(opened.window.into(), size(px(720.), px(460.)));
        cx.run_until_parked();
        let (_, name) = shown(&opened, cx, "endless");
        opened.in_window(cx, |window, cx| {
            window.hover("name-of-endless", cx);
        });
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        let (tip, said) = opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            let tip = window.find("host-tip-name");
            (tip.bounds(), tip.label().map(str::to_string))
        });
        let window = Bounds::new(point(px(0.), px(0.)), size(px(720.), px(460.)));
        assert!(
            tip.top() >= window.top() && tip.bottom() <= window.bottom(),
            "{name:?} {tip:?}"
        );
        assert!(tip.left() >= window.left() && tip.right() <= window.right());
        assert_eq!(said.as_deref(), Some(endless.as_str()));
    }
}

/// Where a part of a host in the list is.
fn part(opened: &Opened, cx: &mut TestAppContext, id: String) -> Bounds<Pixels> {
    opened.in_window(cx, |window, cx| {
        window.refresh();
        window.render_frame(cx);
        window.find(SharedString::from(id)).bounds()
    })
}

/// A name takes room from the address, and sends the label down, only when it
/// does not fit as it is painted.
#[gpui_kit::test]
fn what_fits_looks_as_it_did(cx: &mut TestAppContext) {
    let hosts = vec![
        production("one", "production-database-eu-1", "192.0.2.1"),
        production("till", "Касса", "192.0.2.2"),
    ];
    for cards in [false, true] {
        let opened = open_with(cx, hosts.clone(), |settings| settings.host_cards = cards);
        for width in (720..=1400).step_by(10) {
            cx.simulate_window_resize(opened.window.into(), size(px(width as f32), px(740.)));
            cx.run_until_parked();
            let [name, till] = ["one", "till"].map(|id| part(&opened, cx, format!("name-of-{id}")));
            let [label, till_label] =
                ["one", "till"].map(|id| part(&opened, cx, format!("label-of-{id}")));
            let said = format!("cards {cards} at {width}: {name:?} {label:?}");
            if cards {
                if label.top() >= name.bottom() {
                    // Borders, padding, the badge and its gap.
                    let item = part(&opened, cx, "host-one".into());
                    let room = item.size.width - px(76.);
                    let text = shown(&opened, cx, "one").0;
                    let needed = name.size.width + px(8.) + label.size.width;
                    assert!(text.contains('…') || needed > room - px(1.5), "{said}");
                }
            } else {
                // The address column starts where the one of a short name does,
                // unless the name and its label fill theirs to the end.
                let [address, other] =
                    ["one", "till"].map(|id| part(&opened, cx, format!("address-of-{id}")));
                if address.left() > other.left() + px(0.5) {
                    let spare = address.left() - label.right() - px(12.);
                    assert!(spare < px(1.5), "{said}: {spare:?} spare");
                }
                assert!(till.right() < till_label.left(), "{said}");
            }
        }
    }
}
