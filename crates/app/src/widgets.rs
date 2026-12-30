//! Small pieces shared by the screens.

use crate::assets::{LOGO, LOGO_SMALL};
use boxfish_core::model::{Environment, Host, OsInfo};
use gpui_kit::{
    assets::IconName,
    component::{ActiveTheme as _, Icon, h_flex, v_flex},
    *,
};
use jiff::{Timestamp, civil::Date, tz::TimeZone};
use std::{collections::HashMap, sync::Arc};

/// Logo and brand colour for an `/etc/os-release` ID.
fn os_mark(id: &str) -> (&'static str, u32) {
    match id {
        "ubuntu" => ("ubuntu", 0xe95420),
        "debian" => ("debian", 0xa80030),
        "almalinux" => ("almalinux", 0x0b3a66),
        "centos" => ("centos", 0x6b2c78),
        "raspbian" => ("raspberrypi", 0xb01846),
        "alpine" => ("alpinelinux", 0x0d597f),
        "arch" => ("archlinux", 0x1378b0),
        "fedora" => ("fedora", 0x3c6eb4),
        "freebsd" => ("freebsd", 0xab2b28),
        "gentoo" => ("gentoo", 0x54487a),
        "kali" => ("kalilinux", 0x44657d),
        "linuxmint" => ("linuxmint", 0x4d8a1b),
        "manjaro" => ("manjaro", 0x23803c),
        "nixos" => ("nixos", 0x4663a8),
        "openwrt" => ("openwrt", 0x007fa3),
        "proxmox" => ("proxmox", 0xb85a00),
        "rhel" => ("redhat", 0xcc0000),
        "rocky" => ("rockylinux", 0x0b7d58),
        "synology" => ("synology", 0x3d4a55),
        id if id.starts_with("opensuse") || id == "sles" => ("opensuse", 0x4c7d14),
        _ => ("linux", 0x4a4f57),
    }
}

pub fn os_badge(os: Option<&OsInfo>, side: f32, cx: &App) -> Div {
    let badge = h_flex()
        .flex_none()
        .size(px(side))
        .justify_center()
        .rounded(px(side / 4.))
        .text_size(px(side * 0.62));
    match os {
        Some(os) => {
            let (logo, color) = os_mark(&os.id);
            badge
                .bg(rgb(color))
                .text_color(white())
                .child(Icon::empty().path(format!("os/{logo}.svg")))
        }
        None => badge
            .bg(cx.theme().border)
            .text_color(cx.theme().foreground)
            .child(Icon::new(IconName::Server)),
    }
}

/// What the label of an environment says; a normal host has none.
pub fn environment_name(environment: Environment) -> Option<&'static str> {
    match environment {
        Environment::Normal => None,
        Environment::Test => Some(t!("тестовый")),
        Environment::Production => Some(t!("боевой")),
    }
}

pub fn environment_label(host: &Host, cx: &App) -> Option<Div> {
    let text = environment_name(host.environment)?;
    let color = match host.environment {
        Environment::Production => cx.theme().danger,
        _ => cx.theme().info,
    };
    Some(
        div()
            .flex_none()
            .text_size(px(12.))
            .text_color(color)
            .child(text),
    )
}

/// A caption above a control, with an optional problem under it.
pub fn field(
    label: &'static str,
    control: impl IntoElement,
    problem: Option<&'static str>,
    cx: &App,
) -> Div {
    v_flex()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .text_size(px(13.))
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(control)
        .children(problem.map(|text| {
            div()
                .text_size(px(12.))
                .text_color(cx.theme().danger)
                .child(text)
        }))
}

/// A keyboard shortcut shown inside a field.
pub fn key_hint(text: String, cx: &App) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .rounded(px(4.))
        .border_1()
        .border_color(cx.theme().border)
        .text_size(px(12.))
        .text_color(cx.theme().muted_foreground)
        .whitespace_nowrap()
        .child(text)
}

pub fn empty_state(text: &'static str, cx: &App) -> Div {
    v_flex()
        .w_full()
        .items_center()
        .gap_3()
        .pt(px(72.))
        .px_6()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

/// The logo drawn for exactly the pixels it takes on this screen, so it is
/// sharp at every scale. `side` should be a multiple of 4.
pub fn logo(side: f32, window: &Window, cx: &mut App) -> Img {
    let pixels = (side * window.scale_factor()).round() as i32;
    let small = pixels <= 36;
    let cache = cx.default_global::<Logos>();
    let image = match cache.0.get(&pixels) {
        Some(image) => image.clone(),
        None => {
            let renderer = cx.svg_renderer();
            let size = size(DevicePixels(pixels), DevicePixels(pixels));
            let image = renderer
                .parse_svg(if small { LOGO_SMALL } else { LOGO })
                .and_then(|svg| renderer.render_parsed(&svg, SvgSize::ExactSize(size)))
                .expect("the built-in logo renders");
            cx.default_global::<Logos>().0.insert(pixels, image.clone());
            image
        }
    };
    img(ImageSource::Render(image)).flex_none().size(px(side))
}

/// Rendered once per size: a new image every frame would fill the atlas.
#[derive(Default)]
struct Logos(HashMap<i32, Arc<RenderImage>>);

impl Global for Logos {}

pub fn last_used(seconds: Option<i64>) -> String {
    let zone = TimeZone::system();
    let day = |stamp: Timestamp| stamp.to_zoned_datetime(zone.clone()).date();
    match seconds.and_then(|s| Timestamp::from_second(s).ok()) {
        Some(stamp) => day_name(day(stamp), day(Timestamp::now())),
        None => t!("ни разу").into(),
    }
}

fn day_name(date: Date, today: Date) -> String {
    const MONTHS: [&str; 12] = [
        mark!("января"),
        mark!("февраля"),
        mark!("марта"),
        mark!("апреля"),
        mark!("мая"),
        mark!("июня"),
        mark!("июля"),
        mark!("августа"),
        mark!("сентября"),
        mark!("октября"),
        mark!("ноября"),
        mark!("декабря"),
    ];
    if date == today {
        return t!("сегодня").into();
    }
    if today.yesterday().is_ok_and(|yesterday| yesterday == date) {
        return t!("вчера").into();
    }
    let month = boxfish_lang::get(MONTHS[date.month() as usize - 1]);
    if date.year() == today.year() {
        format!("{} {month}", date.day())
    } else {
        format!("{} {month} {}", date.day(), date.year())
    }
}

#[cfg(test)]
mod tests {
    use super::day_name;
    use jiff::civil::date;

    #[test]
    fn dates_read_naturally() {
        let today = date(2027, 1, 1);
        assert_eq!(day_name(today, today), "сегодня");
        assert_eq!(day_name(date(2026, 12, 31), today), "вчера");
        assert_eq!(day_name(date(2026, 5, 3), today), "3 мая 2026");
        assert_eq!(day_name(date(2027, 3, 8), date(2027, 4, 1)), "8 марта");
    }
}
