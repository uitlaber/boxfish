//! "Telegram": connecting the person's own bot, and what it sends.

use crate::{
    card::{dim, text},
    hub::Agents,
};
use boxfish_telegram::{Problem, Stage, Status};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _, Icon, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputState},
        switch::Switch,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::time::Duration;

/// How long the button says that the code was copied.
const COPIED: Duration = Duration::from_secs(2);

struct Guide {
    agents: Entity<Agents>,
    token: Entity<InputState>,
    computer: Entity<InputState>,
    /// The code just copied, and the timer that forgets it.
    copied: Option<(String, Task<()>)>,
    _subscription: Subscription,
}

impl Guide {
    fn status(&self, cx: &App) -> Status {
        self.agents.read(cx).telegram_status().clone()
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let token = self.token.read(cx).value().to_string();
        if token.trim().is_empty() {
            return;
        }
        let computer = self.computer.read(cx).value().to_string();
        if let Some(telegram) = self.agents.read(cx).telegram() {
            telegram.setup(token, computer);
        }
        // The token is of no more use here.
        self.token
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    fn do_with(&self, run: impl FnOnce(&boxfish_telegram::Telegram), cx: &App) {
        if let Some(telegram) = self.agents.read(cx).telegram() {
            run(telegram);
        }
    }

    fn copy_code(&mut self, code: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
        let timer = cx.background_executor().timer(COPIED);
        // Replacing the task drops the one before it, so its time ends nothing.
        let forget = cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            })
            .ok();
        });
        self.copied = Some((code, forget));
        cx.notify();
    }

    fn row() -> Div {
        h_flex().flex_wrap().justify_end().gap_2()
    }

    fn problem(problem: Option<Problem>, cx: &App) -> Option<Div> {
        let theme = cx.theme();
        problem.map(|problem| {
            h_flex()
                .items_start()
                .gap_2()
                .text_size(px(13.))
                .text_color(theme.danger)
                .child(
                    Icon::new(IconName::TriangleAlert)
                        .size(px(15.))
                        .mt(px(2.))
                        .flex_none(),
                )
                .child(text("telegram-problem", problem.text()).flex_1())
        })
    }

    fn token_step(&self, status: &Status, cx: &Context<Self>) -> Div {
        let checking = status.stage == Stage::Checking;
        v_flex()
            .gap_3()
            .child(text(
                "telegram-steps",
                t!("1. Открой @BotFather, отправь /newbot и придумай имя."),
            ))
            .child(text(
                "telegram-steps-2",
                t!("2. Вставь сюда токен, который он пришлёт."),
            ))
            .child(
                Input::new(&self.token)
                    .id("telegram-token")
                    .aria_label(t!("Токен бота")),
            )
            .child(dim(t!("Как называть этот компьютер в сообщениях:"), cx).text_size(px(13.)))
            .child(
                Input::new(&self.computer)
                    .id("telegram-computer")
                    .aria_label(t!("Название компьютера")),
            )
            .child(
                dim(
                    t!(
                        "Каждому компьютеру нужен свой бот: Telegram отдаёт сообщения бота только одной программе."
                    ),
                    cx,
                )
                .text_size(px(13.)),
            )
            .child(
                dim(
                    t!(
                        "Токен хранится в защищённом хранилище системы. Сообщения идут через серверы Telegram: переписка с ботом не зашифрована от конца до конца."
                    ),
                    cx,
                )
                .text_size(px(13.)),
            )
            .children(Self::problem(status.problem, cx))
            .child(
                Self::row()
                    .child(
                        Button::new("telegram-cancel")
                            .label(t!("Отмена"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("telegram-next")
                            .primary()
                            .label(match checking {
                                true => t!("Проверяю…"),
                                false => t!("Дальше"),
                            })
                            .disabled(checking)
                            .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))),
                    ),
            )
    }

    /// The saved connection is not at hand, so connecting is not offered: it
    /// would write over it.
    fn unopened_step(&self, status: &Status, cx: &Context<Self>) -> Div {
        let locked = status.stage == Stage::Locked;
        v_flex()
            .gap_3()
            .when(status.problem.is_none(), |column| {
                column.child(dim(t!("Читаю запись о подключении…"), cx))
            })
            .children(Self::problem(status.problem, cx))
            .child(
                Self::row()
                    .child(
                        Button::new("telegram-close")
                            .label(t!("Закрыть"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .when(locked, |row| {
                        row.child(
                            Button::new("telegram-retry")
                                .primary()
                                .label(t!("Попробовать снова"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.do_with(|telegram| telegram.retry(), cx)
                                })),
                        )
                    }),
            )
    }

    fn code_step(&self, bot: &str, code: &str, status: &Status, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let spaced = match code.len() {
            6 => format!("{} {}", &code[..3], &code[3..]),
            _ => code.to_string(),
        };
        let copied = self.copied.as_ref().is_some_and(|(was, _)| was == code);
        let code = code.to_string();
        v_flex()
            .gap_3()
            .child(text(
                "telegram-send",
                t!(
                    "Открой @{bot} в Telegram, нажми «Start» и отправь этот код:",
                    bot = bot
                ),
            ))
            .child(
                text("telegram-code", spaced)
                    .py(px(12.))
                    .rounded(px(6.))
                    .bg(theme.sidebar)
                    .flex()
                    .justify_center()
                    .font_family(theme.mono_font_family.clone())
                    .text_size(px(28.))
                    .line_height(px(34.))
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                dim(
                    t!("Бот будет отвечать только тебе. Код действует 5 минут."),
                    cx,
                )
                .text_size(px(13.)),
            )
            .children(Self::problem(status.problem, cx))
            .child(
                Self::row()
                    .child(
                        Button::new("telegram-back")
                            .label(t!("Назад"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.copied = None;
                                this.do_with(|telegram| telegram.cancel(), cx)
                            })),
                    )
                    .child(
                        Button::new("telegram-copy")
                            .primary()
                            // Both labels fit, so the row stands still.
                            .w(px(160.))
                            .label(match copied {
                                true => t!("Скопировано"),
                                false => t!("Копировать код"),
                            })
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.copy_code(code.clone(), cx)),
                            ),
                    ),
            )
    }

    fn switch_row(id: &'static str, label: &'static str, switch: Switch) -> Div {
        h_flex()
            .gap_3()
            .child(text(id, label).flex_1())
            .child(switch.accessibility_label(label))
    }

    fn connected_step(&self, status: &Status, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let Stage::Connected {
            bot,
            computer,
            send,
            away_only,
        } = &status.stage
        else {
            return div();
        };
        let (send, away_only) = (*send, *away_only);
        let sends = Switch::new("telegram-send-switch")
            .checked(send)
            .on_change(cx.listener(|this, on: &bool, _, cx| {
                let on = *on;
                this.do_with(|telegram| telegram.set_send(on), cx)
            }));
        let away = Switch::new("telegram-away-switch")
            .checked(away_only)
            .disabled(!send)
            .on_change(cx.listener(|this, on: &bool, _, cx| {
                let on = *on;
                this.do_with(|telegram| telegram.set_away_only(on), cx)
            }));
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_none().size(px(8.)).rounded_full().bg(theme.success))
                    .child(text(
                        "telegram-connected",
                        t!("Подключён: @{bot}", bot = bot),
                    )),
            )
            .child(
                dim(
                    t!("Этот компьютер в сообщениях: {name}", name = computer),
                    cx,
                )
                .text_size(px(13.)),
            )
            .child(Self::switch_row(
                "telegram-send-label",
                t!("Присылать запросы агентов"),
                sends,
            ))
            .child(Self::switch_row(
                "telegram-away-label",
                t!("Только когда я не за компьютером"),
                away,
            ))
            .child(
                dim(
                    t!(
                        "Не за компьютером: мышь и клавиатура не трогались 2 минуты или экран заблокирован."
                    ),
                    cx,
                )
                .text_size(px(13.)),
            )
            .when(status.tested, |column| {
                column.child(
                    text("telegram-tested", t!("Проверочное сообщение отправлено."))
                        .text_size(px(13.))
                        .text_color(theme.success),
                )
            })
            .children(Self::problem(status.problem, cx))
            .child(
                Self::row()
                    .child(
                        Button::new("telegram-disconnect")
                            .label(t!("Отключить"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.do_with(|telegram| telegram.disconnect(), cx)
                            })),
                    )
                    .child(
                        Button::new("telegram-test")
                            .label(t!("Проверить"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.do_with(|telegram| telegram.test(), cx)
                            })),
                    )
                    .child(
                        Button::new("telegram-done")
                            .primary()
                            .label(t!("Готово"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
    }
}

impl Render for Guide {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let status = self.status(cx);
        match &status.stage {
            Stage::Off | Stage::Checking => self.token_step(&status, cx),
            Stage::Opening | Stage::Locked => self.unopened_step(&status, cx),
            Stage::Code { bot, code, .. } => self.code_step(bot, code, &status, cx),
            Stage::Connected { .. } => self.connected_step(&status, cx),
        }
    }
}

pub(crate) fn open_telegram(agents: Entity<Agents>, window: &mut Window, cx: &mut App) {
    let Some(name) = agents
        .read(cx)
        .telegram()
        .map(|telegram| telegram.computer().to_string())
    else {
        return;
    };
    let token = cx.new(|cx| InputState::new(window, cx).masked(true));
    let computer = cx.new(|cx| InputState::new(window, cx).default_value(name));
    let guide = cx.new(|cx| Guide {
        _subscription: cx.observe(&agents, |_, _, cx| cx.notify()),
        agents,
        token,
        computer,
        copied: None,
    });
    window.open_dialog(cx, move |dialog, _, cx| {
        let title = match guide.read(cx).status(cx).stage {
            Stage::Off | Stage::Checking => t!("Отвечать из Telegram"),
            Stage::Code { .. } => t!("Отправь боту этот код"),
            Stage::Opening | Stage::Locked | Stage::Connected { .. } => "Telegram",
        };
        dialog.title(title).w(px(480.)).child(guide.clone())
    });
}
