//! Names of hosts and agents where the room is short: one line, cut so that
//! alike ones stay apart, whole in a tooltip.

use gpui_kit::{component::tooltip::Tooltip, component::v_flex, *};

/// Lines of the tooltip one name may take, so that it stays in the window.
const TIP_LINES: usize = 6;

/// A name stays one line, whatever it holds.
pub fn one_line(name: &str) -> SharedString {
    name.replace(['\n', '\r'], " ").into()
}

/// The room a name takes on one line in the font of the window.
pub fn name_width(name: &str, weight: FontWeight, size: Pixels, window: &Window) -> Pixels {
    let mut font = window.text_style().font();
    font.weight = weight;
    let name = one_line(name);
    let run = TextRun {
        len: name.len(),
        font,
        color: transparent_black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line = window.text_system().shape_line(name, size, &[run], None);
    line.width.ceil()
}

/// A name that loses its middle when there is no room: alike ones differ at
/// the end as often as at the beginning. The layout is for the tests, which
/// cannot read painted text otherwise.
pub fn cut_name(name: &str) -> (Div, TextLayout) {
    let text = StyledText::new(one_line(name));
    let layout = text.layout().clone();
    let cut = div()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis_middle()
        .child(text);
    (cut, layout)
}

/// A tooltip with the whole names, each under the id a test finds it by.
pub fn names_tip(
    names: Vec<(&'static str, SharedString)>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |window, cx| {
        let names = names.clone();
        Tooltip::element(move |_, _| {
            v_flex()
                .max_w(px(480.))
                .children(names.iter().map(|(id, name)| {
                    let name = one_line(name);
                    div()
                        .id(*id)
                        .role(Role::Label)
                        .test_support()
                        .aria_label(name.clone())
                        .line_clamp(TIP_LINES)
                        .text_ellipsis()
                        .child(name)
                }))
        })
        .build(window, cx)
    }
}
