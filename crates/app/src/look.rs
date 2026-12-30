//! Turns a twelve-colour Boxfish theme into the full set of GPUI Kit colours.

use boxfish_core::theme::{Color, MIN_CONTRAST, Palette};
use boxfish_lang::Language;
use boxfish_terminal::TerminalTheme;
use gpui_kit::{
    component::{Theme, ThemeMode},
    *,
};

/// Sets the language of the window and of the kit's own texts.
pub fn speak(code: &str) {
    let language = Language::chosen(code);
    boxfish_lang::set_language(language);
    gpui_kit::component::set_locale(language.code());
}

pub fn hsla(color: Color) -> Hsla {
    rgb(color.to_u32()).into()
}

pub fn from_hsla(color: Hsla) -> Color {
    let c = color.to_rgb();
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    Color {
        r: byte(c.r),
        g: byte(c.g),
        b: byte(c.b),
    }
}

/// The colour itself when it reads on `on`, otherwise its nearest shade
/// towards `toward` that does.
fn readable(color: Color, on: Color, toward: Color) -> Color {
    (0..=20)
        .map(|step| color.mix(toward, step as f32 / 20.))
        .find(|shade| shade.contrast(on) >= MIN_CONTRAST)
        .unwrap_or(toward)
}

/// The accent as a warning colour in a terminal: on a light theme the plain
/// accent is often too pale to read.
pub fn warn_color(p: &Palette) -> Color {
    readable(p.accent, p.terminal, p.text)
}

/// The accent as the colour of link text: readable on every surface that
/// carries links, so a pale accent is darkened towards the text.
pub fn link_color(p: &Palette) -> Color {
    let surfaces = [p.background, p.sidebar, p.raised];
    (0..=20)
        .map(|step| p.accent.mix(p.text, step as f32 / 20.))
        .find(|shade| {
            surfaces
                .iter()
                .all(|on| shade.contrast(*on) >= MIN_CONTRAST)
        })
        .unwrap_or(p.text)
}

/// The sixteen terminal colours a twelve-colour theme implies.
pub fn terminal_theme(p: &Palette) -> TerminalTheme {
    let rgba = |color: Color| rgb(color.to_u32());
    let fix = |color: Color| readable(color, p.terminal, p.text);
    let bright = |color: Color| fix(color.mix(p.text, 0.25));
    let magenta = p.red.mix(p.blue, 0.5);
    let cyan = p.green.mix(p.blue, 0.5);
    let yellow = warn_color(p);
    let ansi = [
        p.terminal.mix(p.text, 0.18),
        fix(p.red),
        fix(p.green),
        yellow,
        fix(p.blue),
        fix(magenta),
        fix(cyan),
        p.text.mix(p.terminal, 0.12),
        fix(p.text_dim),
        bright(p.red),
        bright(p.green),
        bright(yellow),
        bright(p.blue),
        bright(magenta),
        bright(cyan),
        p.text,
    ];
    TerminalTheme::new(
        rgba(p.text),
        rgba(p.terminal),
        rgba(p.accent),
        ansi.map(rgba),
    )
}

pub fn init(cx: &mut App) {
    let fonts = cx.text_system().all_font_names();
    let known: &[&str] = if cfg!(target_os = "macos") {
        &["SF Mono", "Menlo"]
    } else {
        &["Cascadia Mono", "Cascadia Code", "Consolas"]
    };
    let mono = known
        .iter()
        .copied()
        .find(|name| fonts.iter().any(|font| font == name));
    Theme::update(cx, |theme| {
        if let Some(mono) = mono {
            theme.mono_font_family = mono.into();
        }
        theme.radius = px(6.);
        // The top right corner belongs to the toolbar and the host panel.
        theme.notification.placement = Anchor::BottomRight;
        theme.radius_lg = px(10.);
    });
}

pub fn apply(p: &Palette, cx: &mut App) {
    let dark = p.background.is_dark();
    // Changing the mode reloads the stock colours, so it goes first.
    Theme::update(cx, |theme| {
        theme.mode = if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
    });
    let away = |c: Color, amount| c.mix(p.text, amount);
    let bg = hsla(p.background);
    let side = hsla(p.sidebar);
    let raised = hsla(p.raised);
    let line = hsla(p.line);
    let sel = hsla(p.selection);
    let hover = hsla(p.background.mix(p.selection, 0.55));
    let text = hsla(p.text);
    let dim = hsla(p.text_dim);
    let accent = hsla(p.accent);
    let on = |c: Color| hsla(c.readable_text());

    Theme::update(cx, |theme| {
        let t = &mut theme.colors;
        t.background = bg;
        t.foreground = text;
        t.border = line;
        t.input = line;
        t.window_border = line;
        t.muted = raised;
        t.muted_foreground = dim;
        t.popover = raised;
        t.popover_foreground = text;
        t.accent = sel;
        t.accent_foreground = text;
        t.ring = accent;
        t.caret = accent;
        t.selection = accent.opacity(0.35);
        let link = hsla(link_color(p));
        t.link = link;
        t.link_hover = link;
        t.link_active = link;
        t.progress_bar = accent;
        t.slider_bar = accent;
        t.slider_thumb = text;
        t.drag_border = accent;
        t.drop_target = accent.opacity(0.2);
        t.skeleton = raised;
        t.group_box = raised;
        t.group_box_foreground = text;

        t.button = raised;
        t.button_foreground = text;
        t.button_hover = hsla(away(p.raised, 0.08));
        t.button_active = sel;
        t.secondary = raised;
        t.secondary_foreground = text;
        t.secondary_hover = sel;
        t.secondary_active = sel;
        t.button_secondary = raised;
        t.button_secondary_foreground = text;
        t.button_secondary_hover = hsla(away(p.raised, 0.08));
        t.button_secondary_active = sel;

        t.primary = accent;
        t.primary_foreground = on(p.accent);
        t.primary_hover = hsla(away(p.accent, 0.12));
        t.primary_active = hsla(away(p.accent, 0.2));
        t.button_primary = t.primary;
        t.button_primary_foreground = t.primary_foreground;
        t.button_primary_hover = t.primary_hover;
        t.button_primary_active = t.primary_active;

        t.danger = hsla(p.red);
        t.danger_foreground = on(p.red);
        t.danger_hover = hsla(away(p.red, 0.12));
        t.danger_active = hsla(away(p.red, 0.2));
        t.button_danger = t.danger;
        t.button_danger_foreground = t.danger_foreground;
        t.button_danger_hover = t.danger_hover;
        t.button_danger_active = t.danger_active;
        t.success = hsla(p.green);
        t.success_foreground = on(p.green);
        t.info = hsla(p.blue);
        t.info_foreground = on(p.blue);
        t.warning = accent;
        t.warning_foreground = on(p.accent);
        t.red = t.danger;
        t.green = t.success;
        t.blue = t.info;

        t.list = bg;
        t.list_even = bg;
        t.list_hover = hover;
        t.list_active = sel;
        t.list_active_border = accent;
        t.sidebar = side;
        t.sidebar_foreground = dim;
        t.sidebar_border = line;
        t.sidebar_accent = sel;
        t.sidebar_accent_foreground = text;
        t.tab_bar = side;
        t.tab_bar_segmented = side;
        t.tab = transparent_black();
        t.tab_foreground = dim;
        t.tab_active = sel;
        t.tab_active_foreground = text;
        t.title_bar = side;
        t.title_bar_border = line;
        t.status_bar = side;
        t.status_bar_border = line;
        // The plain line colour hides the thumb of a light theme.
        t.switch = hsla(p.line.mix(p.text_dim, 0.5));
        t.switch_thumb = if dark { text } else { bg };
        t.scrollbar = transparent_black();
        t.scrollbar_thumb = dim.opacity(0.35);
        t.scrollbar_thumb_hover = dim.opacity(0.6);
        t.overlay = black().opacity(if dark { 0.55 } else { 0.3 });
    });
}

#[cfg(test)]
mod tests {
    use super::link_color;
    use boxfish_core::theme::{MIN_CONTRAST, built_in};

    #[test]
    fn links_read_in_every_built_in_theme() {
        let themes = built_in();
        assert_eq!(themes.len(), 6);
        for theme in themes {
            let p = theme.colors;
            let link = link_color(&p);
            for on in [p.background, p.sidebar, p.raised] {
                let contrast = link.contrast(on);
                assert!(contrast >= MIN_CONTRAST, "{}: {contrast:.2}", theme.id);
            }
        }
    }
}
