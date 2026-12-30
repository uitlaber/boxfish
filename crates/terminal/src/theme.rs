//! Terminal colours. The widget takes its own palette so it does not depend on the app theme type.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor, Rgb};
use gpui_kit::{Rgba, rgb};

/// Colours of one terminal.
#[derive(Clone, Debug, PartialEq)]
pub struct TerminalTheme {
    pub foreground: Rgba,
    pub background: Rgba,
    /// Cursor fill. Text under a block cursor is drawn in `background`.
    pub cursor: Rgba,
    /// Selection background; selected text keeps its own colour.
    pub selection: Rgba,
    /// Background of search matches and of the current match.
    pub search_match: Rgba,
    pub search_active: Rgba,
    /// Scrollbar thumb.
    pub scrollbar: Rgba,
    /// The 16 ANSI colours: black, red, green, yellow, blue, magenta, cyan, white, then bright.
    pub ansi: [Rgba; 16],
}

impl TerminalTheme {
    /// Builds a theme from the colours an app theme usually has; the rest is derived.
    pub fn new(foreground: Rgba, background: Rgba, accent: Rgba, ansi: [Rgba; 16]) -> Self {
        Self {
            foreground,
            background,
            cursor: foreground,
            selection: mix(background, accent, 0.35),
            search_match: mix(background, ansi[3], 0.45),
            search_active: ansi[3],
            scrollbar: mix(background, foreground, 0.28),
            ansi,
        }
    }

    pub fn dracula() -> Self {
        Self {
            foreground: rgb(0xf8f8f2),
            background: rgb(0x282a36),
            cursor: rgb(0xf8f8f2),
            selection: rgb(0x44475a),
            search_match: rgb(0x6f5a2c),
            search_active: rgb(0xffb86c),
            scrollbar: rgb(0x565a73),
            ansi: [
                0x21222c, 0xff5555, 0x50fa7b, 0xf1fa8c, 0xbd93f9, 0xff79c6, 0x8be9fd, 0xf8f8f2,
                0x6272a4, 0xff6e6e, 0x69ff94, 0xffffa5, 0xd6acff, 0xff92df, 0xa4ffff, 0xffffff,
            ]
            .map(rgb),
        }
    }

    pub fn light() -> Self {
        Self {
            foreground: rgb(0x24292f),
            background: rgb(0xffffff),
            cursor: rgb(0x24292f),
            selection: rgb(0xb6d5fb),
            search_match: rgb(0xfbe9a0),
            search_active: rgb(0xf5a623),
            scrollbar: rgb(0xc3c8cf),
            ansi: [
                0x24292f, 0xcf222e, 0x116329, 0x7d4e00, 0x0969da, 0x8250df, 0x1b7c83, 0x6e7781,
                0x57606a, 0xa40e26, 0x1a7f37, 0x9a6700, 0x218bff, 0xa475f9, 0x3192aa, 0x8c959f,
            ]
            .map(rgb),
        }
    }

    pub fn is_dark(&self) -> bool {
        luminance(self.background) < 0.4
    }

    /// Colour of palette index 0..=268 (alacritty layout), ignoring program overrides.
    pub(crate) fn indexed(&self, index: usize) -> Rgba {
        match index {
            0..=15 => self.ansi[index],
            16..=231 => {
                let i = index - 16;
                let level = |v: usize| if v == 0 { 0 } else { 55 + 40 * v as u32 };
                rgb(level(i / 36) << 16 | level(i / 6 % 6) << 8 | level(i % 6))
            }
            232..=255 => {
                let v = 8 + 10 * (index as u32 - 232);
                rgb(v << 16 | v << 8 | v)
            }
            256 => self.foreground,
            257 => self.background,
            258 => self.cursor,
            // Dim variants of the eight base colours.
            259..=266 => mix(self.background, self.ansi[index - 259], 0.66),
            267 => self.foreground,
            268 => mix(self.background, self.foreground, 0.66),
            _ => self.foreground,
        }
    }

    /// Resolves a cell colour, honouring colours the program redefined (OSC 4/10/11).
    pub(crate) fn resolve(&self, color: Color, overrides: &Colors) -> Rgba {
        match color {
            Color::Spec(c) => from_rgb(c),
            Color::Named(name) => self.resolve_index(named_index(name), overrides),
            Color::Indexed(i) => self.resolve_index(i as usize, overrides),
        }
    }

    pub(crate) fn resolve_index(&self, index: usize, overrides: &Colors) -> Rgba {
        match overrides[index] {
            Some(c) => from_rgb(c),
            None => self.indexed(index),
        }
    }
}

impl Default for TerminalTheme {
    fn default() -> Self {
        Self::dracula()
    }
}

fn named_index(name: NamedColor) -> usize {
    name as usize
}

pub(crate) fn from_rgb(c: Rgb) -> Rgba {
    Rgba {
        r: c.r as f32 / 255.,
        g: c.g as f32 / 255.,
        b: c.b as f32 / 255.,
        a: 1.,
    }
}

pub(crate) fn to_rgb(c: Rgba) -> Rgb {
    let ch = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    Rgb {
        r: ch(c.r),
        g: ch(c.g),
        b: ch(c.b),
    }
}

/// Moves `amount` (0 to 1) of the way from `a` to `b`.
pub(crate) fn mix(a: Rgba, b: Rgba, amount: f32) -> Rgba {
    let m = |x: f32, y: f32| x + (y - x) * amount;
    Rgba {
        r: m(a.r, b.r),
        g: m(a.g, b.g),
        b: m(a.b, b.b),
        a: 1.,
    }
}

pub(crate) fn luminance(c: Rgba) -> f32 {
    0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_cube_and_grayscale() {
        let theme = TerminalTheme::dracula();
        assert_eq!(theme.indexed(16), rgb(0x000000));
        assert_eq!(theme.indexed(196), rgb(0xff0000));
        assert_eq!(theme.indexed(231), rgb(0xffffff));
        assert_eq!(theme.indexed(232), rgb(0x080808));
        assert_eq!(theme.indexed(255), rgb(0xeeeeee));
        assert_eq!(theme.indexed(1), theme.ansi[1]);
    }

    #[test]
    fn program_override_wins() {
        let theme = TerminalTheme::dracula();
        let mut overrides = Colors::default();
        overrides[1] = Some(Rgb { r: 1, g: 2, b: 3 });
        let got = theme.resolve(Color::Indexed(1), &overrides);
        assert_eq!(to_rgb(got), Rgb { r: 1, g: 2, b: 3 });
        assert_eq!(theme.resolve(Color::Indexed(2), &overrides), theme.ansi[2]);
        let spec = theme.resolve(
            Color::Spec(Rgb {
                r: 255,
                g: 0,
                b: 128,
            }),
            &overrides,
        );
        assert_eq!(
            to_rgb(spec),
            Rgb {
                r: 255,
                g: 0,
                b: 128
            }
        );
    }
}
