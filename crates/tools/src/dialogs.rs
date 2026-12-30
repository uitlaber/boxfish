//! A question with a cancel button and one action, on the window's `Root`.

use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme as _, Icon, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogFooter,
        h_flex, v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::rc::Rc;

actions!(boxfish_tools, [CloseForm]);

pub(crate) const FORM_CONTEXT: &str = "BoxfishForm";

pub(crate) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", CloseForm, Some(FORM_CONTEXT))]);
}

pub type Body = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;
type Run = Rc<dyn Fn(&mut Window, &mut App)>;

/// A warning and the exact command that is about to run.
pub fn command_body(
    id: &'static str,
    about: SharedString,
    command: SharedString,
    danger: bool,
) -> Body {
    Rc::new(move |_, cx| {
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .when(danger, |this| {
                        this.text_color(cx.theme().danger)
                            .child(Icon::new(IconName::TriangleAlert).flex_none())
                    })
                    .child(div().min_w_0().child(about.clone())),
            )
            .child(
                div()
                    .id(id)
                    .test_support()
                    .aria_label(command.clone())
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .p_3()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().background)
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(13.))
                    .child(command.clone()),
            )
            .into_any_element()
    })
}

/// The focus starts on "Отмена", so a stray Enter does nothing.
pub fn confirm(
    title: impl Into<SharedString>,
    body: Body,
    action: (&'static str, &'static str),
    run: Run,
    window: &mut Window,
    cx: &mut App,
) {
    open_confirm(title.into(), body, action, false, run, window, cx);
}

/// [`confirm`] for what destroys nothing: the button is the usual main one.
pub fn confirm_primary(
    title: impl Into<SharedString>,
    body: Body,
    action: (&'static str, &'static str),
    run: Run,
    window: &mut Window,
    cx: &mut App,
) {
    open_confirm(title.into(), body, action, true, run, window, cx);
}

fn open_confirm(
    title: SharedString,
    body: Body,
    action: (&'static str, &'static str),
    primary: bool,
    run: Run,
    window: &mut Window,
    cx: &mut App,
) {
    window.open_dialog(cx, move |dialog, window, cx| {
        let run = run.clone();
        let footer = DialogFooter::new()
            .flex_wrap()
            .gap_2()
            .child(
                Button::new("cancel")
                    .label(t!("Отмена"))
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
            .child(
                Button::new(action.0)
                    .label(action.1)
                    .map(|button| match primary {
                        true => button.primary(),
                        false => button.danger(),
                    })
                    .on_click(move |_, window, cx| {
                        window.close_dialog(cx);
                        run(window, cx);
                    }),
            );
        dialog
            .title(div().child(title.clone()))
            .w(px(460.))
            .close_button(false)
            .overlay_closable(false)
            .child(body(window, cx))
            .footer(footer)
            .on_ok(|_, _, _| false)
    });
}
