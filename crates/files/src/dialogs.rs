//! A question with a few buttons, on the window's `Root`.

use crate::diff::Diff;
use gpui_kit::{
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogFooter,
        h_flex, v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::rc::Rc;

type Run = Rc<dyn Fn(&mut Window, &mut App)>;
type Body = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Look {
    Plain,
    Primary,
    Danger,
}

#[derive(Clone)]
pub(crate) struct Choice {
    id: &'static str,
    label: &'static str,
    look: Look,
    run: Run,
    /// The question stays open after this choice.
    stays: bool,
    disabled: bool,
}

impl Choice {
    pub fn new(
        id: &'static str,
        label: &'static str,
        look: Look,
        run: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id,
            label,
            look,
            run: Rc::new(run),
            stays: false,
            disabled: false,
        }
    }

    pub fn stays(mut self) -> Self {
        self.stays = true;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn cancel() -> Self {
        Self::new("cancel", t!("Отмена"), Look::Plain, |_, _| {})
    }
}

#[derive(Clone)]
pub(crate) struct Question {
    title: SharedString,
    body: Body,
    choices: Vec<Choice>,
    diff: Option<Rc<Diff>>,
    /// A line beside the buttons.
    note: Option<SharedString>,
    /// Room for text to read.
    wide: bool,
    /// The choice Escape takes; `None` just closes.
    escape: Option<usize>,
}

impl Question {
    pub fn new(title: impl Into<SharedString>, choices: Vec<Choice>) -> Self {
        Self {
            title: title.into(),
            body: Rc::new(|_, _| div().into_any_element()),
            choices,
            diff: None,
            note: None,
            wide: false,
            escape: None,
        }
    }

    pub fn text(mut self, lines: Vec<SharedString>) -> Self {
        self.body = Rc::new(move |_, cx| {
            v_flex()
                .gap_2()
                .text_color(cx.theme().muted_foreground)
                .children(lines.iter().cloned().map(|line| div().child(line)))
                .into_any_element()
        });
        self
    }

    pub fn body(mut self, body: impl Fn(&mut Window, &mut App) -> AnyElement + 'static) -> Self {
        self.body = Rc::new(body);
        self
    }

    /// Shows the changes under the text; the dialog gets wider for them.
    pub fn diff(mut self, diff: Diff) -> Self {
        self.diff = Some(Rc::new(diff));
        self
    }

    pub fn wide(mut self) -> Self {
        self.wide = true;
        self
    }

    pub fn note(mut self, note: impl Into<SharedString>) -> Self {
        self.note = Some(note.into());
        self
    }

    pub fn escape(mut self, at: usize) -> Self {
        self.escape = Some(at);
        self
    }

    pub fn open(self, window: &mut Window, cx: &mut App) {
        window.open_dialog(cx, move |dialog, window, cx| {
            let question = self.clone();
            let body = (question.body)(window, cx);
            let footer = DialogFooter::new()
                .flex_wrap()
                .gap_2()
                .children(question.note.clone().map(|note| {
                    div()
                        .flex_1()
                        .min_w(px(180.))
                        .text_size(px(13.))
                        .text_color(cx.theme().muted_foreground)
                        .child(note)
                }))
                .children(question.choices.iter().map(|choice| {
                    let (run, stays) = (choice.run.clone(), choice.stays);
                    Button::new(choice.id)
                        .label(choice.label)
                        .disabled(choice.disabled)
                        .map(|button| match choice.look {
                            Look::Plain => button,
                            Look::Primary => button.primary(),
                            Look::Danger => button.danger(),
                        })
                        .on_click(move |_, window, cx| {
                            if !stays {
                                window.close_dialog(cx);
                            }
                            run(window, cx);
                        })
                }));
            let width = match question.wide || question.diff.is_some() {
                true => px(760.).min(window.viewport_size().width - px(32.)),
                false => px(440.),
            };
            let escape = question.escape.map(|at| question.choices[at].run.clone());
            dialog
                .title(
                    h_flex()
                        .gap_3()
                        .child(div().flex_1().min_w_0().child(question.title.clone()))
                        .children(question.diff.as_ref().and_then(|diff| diff.counts(cx))),
                )
                .w(width)
                .close_button(false)
                .overlay_closable(false)
                .child(
                    v_flex()
                        .gap_3()
                        .child(body)
                        .children(question.diff.as_ref().map(|diff| diff.view(window, cx))),
                )
                .footer(footer)
                // The first button, "Отмена", has the focus: Enter takes the
                // focused button, and nothing happens by itself.
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, window, cx| {
                    if let Some(run) = escape.clone() {
                        window.defer(cx, move |window, cx| run(window, cx));
                    }
                    true
                })
        });
    }
}
