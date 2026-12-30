//! "Подключить агента": the line to run or the block to paste.

use crate::card::{dim, text};
use boxfish_mcp::SetupLines;
use gpui_kit::{
    component::{
        ActiveTheme as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogFooter,
        tab::{Tab, TabBar},
        v_flex,
    },
    *,
};

struct Guide {
    lines: SetupLines,
    kind: usize,
    copied: bool,
}

impl Guide {
    fn note(&self) -> &'static str {
        match self.kind {
            2 => t!("Добавь в файл настроек MCP своего агента:"),
            _ => t!("Выполни в терминале:"),
        }
    }

    fn line(&self) -> &str {
        match self.kind {
            0 => &self.lines.claude,
            1 => &self.lines.codex,
            _ => &self.lines.json,
        }
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.line().to_string()));
        self.copied = true;
        cx.notify();
    }
}

impl Render for Guide {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        v_flex()
            .gap_3()
            .child(dim(
                t!(
                    "Агент увидит только хосты, где ты включил доступ. Пароли и ключи ему не \
                 передаются."
                ),
                cx,
            ))
            .child(
                TabBar::new("connect-kind")
                    .segmented()
                    .w_full()
                    .selected_index(self.kind)
                    .child(Tab::new().flex_1().label("Claude Code"))
                    .child(Tab::new().flex_1().label("Codex"))
                    .child(Tab::new().flex_1().label(t!("Другой")))
                    .on_click(cx.listener(|this, at: &usize, _, cx| {
                        this.kind = *at;
                        this.copied = false;
                        cx.notify();
                    })),
            )
            .child(dim(self.note(), cx).text_size(px(13.)))
            .child(
                text("connect-line", self.line().to_string())
                    .px(px(11.))
                    .py(px(9.))
                    .rounded(px(6.))
                    .bg(theme.sidebar)
                    .font_family(theme.mono_font_family.clone())
                    .text_size(px(13.)),
            )
            .child(
                text(
                    "connect-copied",
                    if self.copied {
                        t!("Скопировано")
                    } else {
                        ""
                    },
                )
                .h(px(18.))
                .text_size(px(13.))
                .text_color(theme.success),
            )
    }
}

pub fn open_connect(lines: SetupLines, window: &mut Window, cx: &mut App) {
    let guide = cx.new(|_| Guide {
        lines,
        kind: 0,
        copied: false,
    });
    window.open_dialog(cx, move |dialog, _, _| {
        let copy = guide.clone();
        dialog
            .title(t!("Подключить агента"))
            .w(px(520.))
            .child(guide.clone())
            .footer(
                DialogFooter::new()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("connect-close")
                            .label(t!("Закрыть"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("connect-copy")
                            .primary()
                            .label(t!("Скопировать"))
                            .on_click(move |_, _, cx| copy.update(cx, |guide, cx| guide.copy(cx))),
                    ),
            )
    });
}
