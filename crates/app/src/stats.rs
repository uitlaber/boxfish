//! The server's processor, memory and disk in the status bar of its tab.

use boxfish_core::ssh::{CpuTime, Disk, Memory, ServerStats};
use gpui_kit::{
    component::{ActiveTheme as _, h_flex, tooltip::Tooltip},
    *,
};
use std::time::Duration;

/// Between two looks at the server.
const EVERY: Duration = Duration::from_secs(5);
/// In a row; after them this connection is not asked again.
const FAILURES: u8 = 3;
/// Percent from which a value is shown as a problem.
const FULL: u8 = 90;

/// What the last looks at the server gave.
#[derive(Default)]
pub struct Stats {
    last_cpu: Option<CpuTime>,
    cpu: Option<u8>,
    memory: Option<Memory>,
    disks: Vec<Disk>,
    failures: u8,
}

impl Stats {
    /// `None` for a look that failed.
    pub fn take(&mut self, found: Option<ServerStats>) {
        let Some(found) = found else {
            self.failures += 1;
            if self.gave_up() {
                // Old numbers would pass for the present ones.
                *self = Self {
                    failures: self.failures,
                    ..Self::default()
                };
            }
            return;
        };
        self.failures = 0;
        self.cpu = match (found.cpu, self.last_cpu) {
            (Some(now), Some(before)) => now.since(&before),
            _ => None,
        };
        self.last_cpu = found.cpu;
        self.memory = found.memory;
        self.disks = found.disks;
    }

    pub fn gave_up(&self) -> bool {
        self.failures >= FAILURES
    }

    pub fn is_empty(&self) -> bool {
        self.cpu.is_none() && self.memory.is_none() && self.disks.is_empty()
    }

    /// How long to wait before the next look. The processor's load needs two
    /// of them, so the second one follows the first soon.
    pub fn pause(&self) -> Duration {
        match (self.last_cpu, self.cpu) {
            (Some(_), None) => Duration::from_secs(1),
            _ => EVERY,
        }
    }

    /// The parts for the bar. Without `wide` the numbers go without bars.
    pub fn view(&self, wide: bool, cx: &App) -> Vec<AnyElement> {
        let mut parts = Vec::new();
        if let Some(cpu) = self.cpu {
            let about = t!("Загрузка процессора за последние секунды").to_string();
            parts.push(part(
                "cpu",
                t!("ЦП"),
                format!("{cpu}%"),
                cpu,
                about,
                wide,
                cx,
            ));
        }
        if let Some(memory) = self.memory {
            let percent = memory.percent();
            let amounts = t!("{} из {} ГБ", gb(memory.used), gb(memory.total));
            let (text, about) = match wide {
                true => (amounts, t!("Занято памяти: {percent}%", percent = percent)),
                false => (
                    format!("{percent}%"),
                    t!("Занято памяти: {amounts}", amounts = amounts),
                ),
            };
            parts.push(part("memory", t!("Память"), text, percent, about, wide, cx));
        }
        if let Some(disk) = self.disks.first() {
            let name = match disk.mount.as_str() {
                "/" => t!("Диск").to_string(),
                mount => t!("Диск {mount}", mount = mount),
            };
            let all: Vec<String> = self
                .disks
                .iter()
                .take(8)
                .map(|disk| {
                    t!(
                        "{}: занято {}%, свободно {} ГБ",
                        disk.mount,
                        disk.percent,
                        gb(disk.free_kb)
                    )
                })
                .collect();
            let text = format!("{}%", disk.percent);
            let about = all.join("\n");
            parts.push(part("disk", &name, text, disk.percent, about, wide, cx));
        }
        parts
    }
}

/// Tenths while they matter: "5,2", "16".
fn gb(kb: u64) -> String {
    let tenths = (kb as f64 / 1024. / 1024. * 10.).round() as u64;
    match (tenths / 10, tenths % 10) {
        (whole, 0) => whole.to_string(),
        (whole, _) if whole >= 100 => whole.to_string(),
        (whole, tenth) => boxfish_lang::decimal(&format!("{whole}.{tenth}")),
    }
}

fn part(
    id: &'static str,
    name: &str,
    text: String,
    percent: u8,
    about: String,
    bar: bool,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let full = percent >= FULL;
    let color = if full { theme.danger } else { theme.primary };
    let about = SharedString::from(about);
    let mut whole = h_flex()
        .id(SharedString::from(format!("stats-{id}")))
        .test_support()
        .aria_label(format!("{name} {text}"))
        .flex_none()
        .gap(px(6.))
        .tooltip(move |window, cx| Tooltip::new(about.clone()).build(window, cx))
        .child(
            div()
                .max_w(px(200.))
                .truncate()
                .child(format!("{name} {text}")),
        );
    if full {
        whole = whole.text_color(theme.danger);
    }
    if bar {
        whole = whole.child(
            div()
                .w(px(44.))
                .h(px(5.))
                .rounded(px(3.))
                .overflow_hidden()
                .bg(theme.accent)
                .child(
                    div()
                        .h_full()
                        .w(relative(percent as f32 / 100.))
                        .rounded(px(3.))
                        .bg(color),
                ),
        );
    }
    whole.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::gb;

    #[test]
    fn sizes_are_short() {
        let shown = [1024 * 1024 * 16, 5_452_595, 1024 * 1024 * 250 + 400_000, 0].map(gb);
        assert_eq!(shown, ["16", "5,2", "250", "0"]);
    }
}
