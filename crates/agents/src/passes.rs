//! Temporary permissions on the screen: a strip under the tabs and the list on
//! the page. They only show what the broker says and take it back.

use crate::{card::text, hub::Agents};
use boxfish_mcp::Pass;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use jiff::{Timestamp, tz::TimeZone};
use std::time::{Duration, SystemTime};

/// One strip.
pub(crate) const STRIP: f32 = 36.;
/// More of them scroll.
const STRIPS: usize = 4;

/// The host keeps this much of its name beside a long name of an agent.
const LEAST_HOST: Pixels = px(72.);

/// The width of a name on a strip.
fn strong_width(name: &str, window: &Window) -> Pixels {
    let mut font = window.text_style().font();
    font.weight = FontWeight::SEMIBOLD;
    // One line, as the strip shows it.
    let name = name.replace(['\n', '\r'], " ");
    let run = TextRun {
        len: name.len(),
        font,
        color: transparent_black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window
        .text_system()
        .shape_line(name.into(), px(13.), &[run], None);
    line.width.ceil()
}

/// Room the strips take under the tabs.
pub(crate) fn strips_height(count: usize) -> f32 {
    STRIP * count.min(STRIPS) as f32
}

/// `14:32`, `1:05:00`. A started second counts, so that zero means the end.
pub(crate) fn countdown(left: Duration) -> String {
    let seconds = left.as_secs() + u64::from(left.subsec_nanos() > 0);
    let (minutes, seconds) = (seconds / 60, seconds % 60);
    match minutes / 60 {
        0 => format!("{minutes:02}:{seconds:02}"),
        hours => format!("{hours}:{:02}:{seconds:02}", minutes % 60),
    }
}

/// `12:46`, `завтра, 00:10`: the end of a term, which is a day at most.
pub(crate) fn moment(at: SystemTime, now: SystemTime, zone: &TimeZone) -> String {
    let day = |time: SystemTime| {
        let stamp = Timestamp::try_from(time).ok()?;
        Some(stamp.to_zoned_datetime(zone.clone()))
    };
    let (Some(at), Some(now)) = (day(at), day(now)) else {
        return String::new();
    };
    let time = at.strftime("%H:%M").to_string();
    match at.date() == now.date() {
        true => time,
        false => t!("завтра, {time}", time = time),
    }
}

fn name(pass: &Pass) -> SharedString {
    match pass.agent.claimed_name.trim().is_empty() {
        true => t!("Без имени").into(),
        false => pass.agent.claimed_name.clone().into(),
    }
}

/// Redraws its view when a second goes.
struct Ticks {
    task: Option<Task<()>>,
    _watch: Subscription,
}

trait Ticking: Render {
    fn agents(&self) -> &Entity<Agents>;
    fn ticks(&mut self) -> &mut Ticks;

    fn tick(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let passes = self.agents().read(cx).passes();
        // The next second of the one that is nearest to it.
        let nap = passes.iter().map(|pass| {
            let part = Duration::from_nanos(pass.left.subsec_nanos().into());
            part.max(Duration::from_millis(1))
        });
        self.ticks().task = nap.min().map(|nap| {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(nap + Duration::from_millis(10))
                    .await;
                this.update(cx, |this, cx| this.tick(cx)).ok();
            })
        });
    }
}

fn ticks<V: Ticking>(agents: &Entity<Agents>, cx: &mut Context<V>) -> Ticks {
    let watch = cx.observe(agents, |this: &mut V, _, cx| this.tick(cx));
    Ticks {
        task: None,
        _watch: watch,
    }
}

fn take_back(id: String, pass: &Pass, agents: &Entity<Agents>) -> Button {
    let (agents, at) = (agents.clone(), pass.id);
    let label = t!(
        "Забрать: {agent} на {host}",
        agent = name(pass),
        host = pass.host_name
    );
    Button::new(SharedString::from(id))
        .danger()
        .outline()
        .small()
        .flex_none()
        .label(t!("Забрать"))
        .accessibility_label(label)
        .on_click(move |_, _, cx| agents.update(cx, |agents, cx| agents.take_back(at, cx)))
}

/// `осталось 14:32`
fn left(pass: &Pass, cx: &App) -> Div {
    h_flex()
        .flex_none()
        .gap(px(5.))
        .text_size(px(13.))
        .whitespace_nowrap()
        .child(
            div()
                .text_color(cx.theme().foreground)
                .child(t!("осталось")),
        )
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(countdown(pass.left)),
        )
}

/// The strips under the tabs, one for each permission. Empty without any.
pub struct PassStrips {
    agents: Entity<Agents>,
    ticks: Ticks,
}

impl PassStrips {
    pub fn new(agents: Entity<Agents>, cx: &mut Context<Self>) -> Self {
        let ticks = ticks(&agents, cx);
        let mut this = Self { agents, ticks };
        this.tick(cx);
        this
    }
}

impl Ticking for PassStrips {
    fn agents(&self) -> &Entity<Agents> {
        &self.agents
    }

    fn ticks(&mut self) -> &mut Ticks {
        &mut self.ticks
    }
}

impl Render for PassStrips {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let passes = self.agents.read(cx).passes();
        let theme = cx.theme();
        let strips = passes.iter().enumerate().map(|(at, pass)| {
            let spoken = t!(
                "{agent} делает всё без вопросов на {host}, осталось {left}",
                agent = name(pass),
                host = pass.host_name,
                left = countdown(pass.left)
            );
            let strong = |part: &str, text: SharedString| {
                div()
                    .id(SharedString::from(format!("pass-strip-{part}-{at}")))
                    .test_support()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(text)
            };
            h_flex()
                .id(SharedString::from(format!("pass-strip-{at}")))
                .role(Role::Label)
                .test_support()
                .aria_label(SharedString::from(spoken))
                .flex_none()
                .h(px(STRIP))
                .px_4()
                .gap(px(10.))
                .border_b_1()
                .border_color(theme.danger)
                .bg(theme.danger.opacity(0.18))
                .child(
                    Icon::new(IconName::Timer)
                        .size(px(16.))
                        .flex_none()
                        .text_color(theme.danger),
                )
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(5.))
                        .text_size(px(13.))
                        .child(strong("agent", name(pass)))
                        .child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .child(t!("делает всё без вопросов на")),
                        )
                        .child({
                            // The host gives way first, down to its least
                            // width. Only then does the agent: it names itself,
                            // and a long name must not push out the rest.
                            let mut host = strong("host", pass.host_name.clone().into());
                            // So much that the share of the agent is lost in rounding.
                            host.style().flex_shrink = Some(1e12);
                            host.min_w(strong_width(&pass.host_name, window).min(LEAST_HOST))
                        }),
                )
                .child(left(pass, cx))
                .child(take_back(format!("pass-take-{at}"), pass, &self.agents))
        });
        v_flex()
            .id("pass-strips")
            .flex_none()
            .w_full()
            .max_h(px(strips_height(STRIPS)))
            .overflow_y_scroll()
            .bg(theme.background)
            .children(strips)
    }
}

/// The same permissions as a section of the page. Empty without any.
pub(crate) struct PassList {
    agents: Entity<Agents>,
    ticks: Ticks,
}

impl PassList {
    pub(crate) fn new(agents: Entity<Agents>, cx: &mut Context<Self>) -> Self {
        let ticks = ticks(&agents, cx);
        let mut this = Self { agents, ticks };
        this.tick(cx);
        this
    }
}

impl Ticking for PassList {
    fn agents(&self) -> &Entity<Agents> {
        &self.agents
    }

    fn ticks(&mut self) -> &mut Ticks {
        &mut self.ticks
    }
}

impl Render for PassList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let narrow = window.viewport_size().width <= px(800.);
        let passes = self.agents.read(cx).passes();
        let theme = cx.theme();
        let (now, zone) = (SystemTime::now(), TimeZone::system());
        let rows = passes.iter().enumerate().map(|(at, pass)| {
            let until = t!("до {moment}", moment = moment(pass.until, now, &zone));
            let spoken = t!(
                "{agent} делает всё без вопросов на {host}, осталось {left}",
                agent = name(pass),
                host = pass.host_name,
                left = countdown(pass.left)
            );
            h_flex()
                .id(SharedString::from(format!("pass-row-{at}")))
                .role(Role::Label)
                .test_support()
                .aria_label(SharedString::from(format!("{spoken}, {until}")))
                .h(px(40.))
                .gap(px(10.))
                .border_b_1()
                .border_color(theme.border)
                .child(
                    Icon::new(IconName::Timer)
                        .size(px(16.))
                        .flex_none()
                        .text_color(theme.danger),
                )
                .child(
                    div()
                        .min_w_0()
                        .max_w(px(180.))
                        .truncate()
                        .child(pass.host_name.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(theme.danger)
                        .child(t!("боевой")),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(name(pass)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.))
                        .text_color(theme.muted_foreground)
                        .when(!narrow, |this| this.child(t!("делает всё без вопросов"))),
                )
                .child(left(pass, cx))
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(px(13.))
                        .text_color(theme.muted_foreground)
                        .child(until),
                )
                .child(take_back(format!("pass-end-{at}"), pass, &self.agents))
        });
        v_flex().when(!passes.is_empty(), |this| {
            this.gap_1()
                .child(
                    text("passes-title", t!("Разрешено на время"))
                        .text_size(px(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.muted_foreground),
                )
                .child(v_flex().children(rows))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Duration, SystemTime, TimeZone, Timestamp, countdown, moment};

    #[test]
    fn what_is_left_is_counted_down_to_zero() {
        let text = |ms: u64| countdown(Duration::from_millis(ms));
        assert_eq!(text(0), "00:00");
        assert_eq!(text(1), "00:01");
        assert_eq!(text(872_000), "14:32");
        assert_eq!(text(899_990), "15:00");
        assert_eq!(text(3_600_000), "1:00:00");
        assert_eq!(text(86_399_500), "24:00:00");
        assert_eq!(text(3_905_000), "1:05:05");
    }

    #[test]
    fn tomorrow_is_named() {
        let zone = TimeZone::fixed(jiff::tz::offset(5));
        let stamp: Timestamp = "2026-12-31T18:50:00Z".parse().unwrap();
        let since = Duration::from_secs(stamp.as_second() as u64);
        let now = SystemTime::UNIX_EPOCH + since;
        let end = |minutes: u64| moment(now + Duration::from_secs(minutes * 60), now, &zone);
        assert_eq!(end(9), "23:59");
        assert_eq!(end(20), "завтра, 00:10");
        assert_eq!(end(24 * 60), "завтра, 23:50");
        let _english = boxfish_lang::Here::new(boxfish_lang::Language::English);
        assert_eq!(end(20), "tomorrow, 00:10");
    }
}
