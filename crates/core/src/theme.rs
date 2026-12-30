//! Twelve-colour themes and the file format they are shared in.

use serde::{Deserialize, Serialize};
use std::fmt;
use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub const fn hex(value: u32) -> Self {
        Self {
            r: (value >> 16) as u8,
            g: (value >> 8) as u8,
            b: value as u8,
        }
    }

    pub fn to_u32(self) -> u32 {
        (self.r as u32) << 16 | (self.g as u32) << 8 | self.b as u32
    }

    /// Accepts `#rrggbb` and `#rgb`, with or without the `#`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let digits = text.strip_prefix('#').unwrap_or(text);
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        match digits.len() {
            6 => u32::from_str_radix(digits, 16).ok().map(Self::hex),
            3 => {
                let long: String = digits.chars().flat_map(|c| [c, c]).collect();
                u32::from_str_radix(&long, 16).ok().map(Self::hex)
            }
            _ => None,
        }
    }

    fn luminance(self) -> f64 {
        let channel = |v: u8| {
            let v = v as f64 / 255.;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(self.r) + 0.7152 * channel(self.g) + 0.0722 * channel(self.b)
    }

    /// WCAG contrast ratio, from 1 to 21.
    pub fn contrast(self, other: Self) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    pub fn is_dark(self) -> bool {
        self.luminance() < 0.18
    }

    /// Moves `amount` (0 to 1) of the way to `other`.
    pub fn mix(self, other: Self, amount: f32) -> Self {
        let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * amount).round() as u8;
        Self {
            r: mix(self.r, other.r),
            g: mix(self.g, other.g),
            b: mix(self.b, other.b),
        }
    }

    /// Text that stays readable on this colour, tinted with it.
    pub fn readable_text(self) -> Self {
        let dark = self.mix(Self::hex(0x000000), 0.85);
        let light = Self::hex(0xffffff);
        if self.contrast(dark) >= self.contrast(light) {
            dark
        } else {
            light
        }
    }
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:06x}", self.to_u32())
    }
}

impl Serialize for Color {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Color {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Self::parse(&text).ok_or_else(|| serde::de::Error::custom(format!("bad color {text}")))
    }
}

macro_rules! palette {
    ($($field:ident $key:literal $label:expr,)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub struct Palette { $(#[serde(rename = $key)] pub $field: Color,)* }

        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[allow(non_camel_case_types)]
        pub enum Slot { $($field,)* }

        impl Slot {
            pub const ALL: &[Slot] = &[$(Slot::$field,)*];
            pub fn key(self) -> &'static str { match self { $(Slot::$field => $key,)* } }
            pub fn label(self) -> &'static str { match self { $(Slot::$field => boxfish_lang::get($label),)* } }
        }

        impl Palette {
            pub fn get(&self, slot: Slot) -> Color { match slot { $(Slot::$field => self.$field,)* } }
            pub fn set(&mut self, slot: Slot, color: Color) { match slot { $(Slot::$field => self.$field = color,)* } }
        }
    };
}

palette! {
    background "bg" mark!("Фон"),
    sidebar "side" mark!("Боковая панель"),
    raised "raise" mark!("Поля и кнопки"),
    line "line" mark!("Линии"),
    selection "sel" mark!("Выделение"),
    text "fg" mark!("Текст"),
    text_dim "dim" mark!("Второстепенный текст"),
    accent "fish" mark!("Акцент"),
    terminal "term" mark!("Фон терминала"),
    green "ok" mark!("Зелёный"),
    blue "test" mark!("Синий"),
    red "prod" mark!("Красный"),
}

impl Palette {
    /// The least readable text in the theme: below 4.5 it strains the eyes.
    pub fn lowest_contrast(&self) -> f64 {
        [
            (self.text, self.background),
            (self.text, self.sidebar),
            (self.text, self.raised),
            (self.text, self.selection),
            (self.text, self.terminal),
            (self.text_dim, self.background),
            (self.text_dim, self.sidebar),
        ]
        .into_iter()
        .map(|(a, b)| a.contrast(b))
        .fold(f64::INFINITY, f64::min)
    }
}

pub const MIN_CONTRAST: f64 = 4.5;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Theme {
    pub id: String,
    pub name: String,
    pub colors: Palette,
}

pub const DEFAULT_THEME: &str = "dracula";
pub const DEFAULT_LIGHT_THEME: &str = "boxfish-light";

/// Built-in themes cannot be edited, only copied.
pub fn built_in() -> Vec<Theme> {
    // Same order as `palette!`.
    let theme = |id: &str, name: &str, c: [u32; 12]| {
        let c = c.map(Color::hex);
        Theme {
            id: id.into(),
            name: name.into(),
            colors: Palette {
                background: c[0],
                sidebar: c[1],
                raised: c[2],
                line: c[3],
                selection: c[4],
                text: c[5],
                text_dim: c[6],
                accent: c[7],
                terminal: c[8],
                green: c[9],
                blue: c[10],
                red: c[11],
            },
        }
    };
    vec![
        theme(
            DEFAULT_THEME,
            "Dracula",
            [
                0x282a36, 0x21222c, 0x343746, 0x44475a, 0x44475a, 0xf8f8f2, 0xa4abc8, 0xbd93f9,
                0x21222c, 0x50fa7b, 0x8be9fd, 0xff7b7b,
            ],
        ),
        theme(
            "boxfish-dark",
            t!("Boxfish тёмная"),
            [
                0x131c20, 0x0f171a, 0x1b262b, 0x27343a, 0x22323a, 0xdfe7e8, 0x8fa1a6, 0xf3c33c,
                0x0c1316, 0x63c58c, 0x5fb8d9, 0xf0705f,
            ],
        ),
        theme(
            DEFAULT_LIGHT_THEME,
            t!("Boxfish светлая"),
            [
                0xfafcfc, 0xeef3f3, 0xffffff, 0xd6e0e1, 0xdfeaec, 0x17242a, 0x5b6d73, 0xf0bb27,
                0xfdfefe, 0x22804e, 0x17779b, 0xc43d2c,
            ],
        ),
        theme(
            "midnight",
            t!("Полночь"),
            [
                0x15182b, 0x101323, 0x1f2338, 0x2c314a, 0x292f4b, 0xe4e7f4, 0x969db9, 0x5aa9ff,
                0x0e1120, 0x63c58c, 0x5fb8d9, 0xf0705f,
            ],
        ),
        theme(
            "nord",
            "Nord",
            [
                0x2e3440, 0x292e39, 0x3b4252, 0x434c5e, 0x434c5e, 0xeceff4, 0xa9b4c6, 0x88c0d0,
                0x272c36, 0xa3be8c, 0x81a1c1, 0xe58a93,
            ],
        ),
        theme(
            "solarized-light",
            t!("Solarized светлая"),
            [
                0xfdf6e3, 0xeee8d5, 0xfffaf0, 0xd9d2bd, 0xe6dfc8, 0x073642, 0x52646a, 0x268bd2,
                0xfdf6e3, 0x647000, 0x1f7a74, 0xc02f2c,
            ],
        ),
    ]
}

const FORMAT: &str = "boxfish-theme";
const VERSION: u64 = 1;
const MAX_NAME: usize = 40;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ImportError {
    #[error("{}", t!("Файл повреждён: это не JSON."))]
    NotJson,
    #[error("{}", t!("Это не тема Boxfish."))]
    NotATheme,
    #[error("{}", t!("Тема сделана в более новой версии Boxfish. Обновите приложение."))]
    TooNew,
    #[error("{}", t!("В теме нет цветов: {}.", .0.join(", ")))]
    Missing(Vec<&'static str>),
    #[error("{}", t!("Не удалось прочитать цвета: {}.", .0.join(", ")))]
    BadColors(Vec<&'static str>),
}

impl Theme {
    pub fn export(&self) -> String {
        #[derive(Serialize)]
        struct File<'a> {
            format: &'a str,
            version: u64,
            name: &'a str,
            colors: &'a Palette,
        }
        serde_json::to_string_pretty(&File {
            format: FORMAT,
            version: VERSION,
            name: &self.name,
            colors: &self.colors,
        })
        .expect("a palette is always valid JSON")
    }

    /// Reads a shared theme and gives it a new id.
    pub fn import(text: &str) -> Result<Self, ImportError> {
        let text = text.trim_start_matches('\u{feff}');
        let file: serde_json::Value =
            serde_json::from_str(text).map_err(|_| ImportError::NotJson)?;
        if file["format"].as_str() != Some(FORMAT) {
            return Err(ImportError::NotATheme);
        }
        if file["version"].as_u64().unwrap_or(1) > VERSION {
            return Err(ImportError::TooNew);
        }
        let mut colors = built_in()[0].colors;
        let (mut missing, mut bad) = (Vec::new(), Vec::new());
        for &slot in Slot::ALL {
            match &file["colors"][slot.key()] {
                serde_json::Value::Null => missing.push(slot.label()),
                value => match value.as_str().and_then(Color::parse) {
                    Some(color) => colors.set(slot, color),
                    None => bad.push(slot.label()),
                },
            }
        }
        if !missing.is_empty() {
            return Err(ImportError::Missing(missing));
        }
        if !bad.is_empty() {
            return Err(ImportError::BadColors(bad));
        }
        let name = clean_name(file["name"].as_str().unwrap_or_default());
        Ok(Self {
            id: crate::model::new_id(),
            name: if name.is_empty() {
                t!("Без названия").into()
            } else {
                name
            },
            colors,
        })
    }
}

fn clean_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    name.trim().chars().take(MAX_NAME).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_then_import_keeps_everything_but_the_id() {
        for theme in built_in() {
            let copy = Theme::import(&theme.export()).unwrap();
            assert_eq!((&copy.name, copy.colors), (&theme.name, theme.colors));
            assert_ne!(copy.id, theme.id);
        }
    }

    #[test]
    fn import_explains_what_is_wrong() {
        let theme = built_in().remove(0);
        assert_eq!(Theme::import("{"), Err(ImportError::NotJson));
        assert_eq!(Theme::import("[]"), Err(ImportError::NotATheme));
        let edit = |f: &dyn Fn(&mut serde_json::Value)| {
            let mut value = serde_json::from_str(&theme.export()).unwrap();
            f(&mut value);
            Theme::import(&value.to_string())
        };
        assert_eq!(edit(&|v| v["version"] = 2.into()), Err(ImportError::TooNew));
        let missing = edit(&|v| {
            v["colors"].as_object_mut().unwrap().remove("fish");
            v["colors"].as_object_mut().unwrap().remove("bg");
        });
        assert_eq!(missing, Err(ImportError::Missing(vec!["Фон", "Акцент"])));
        assert_eq!(
            edit(&|v| v["colors"]["dim"] = "красный".into()),
            Err(ImportError::BadColors(vec!["Второстепенный текст"]))
        );
        let unnamed = edit(&|v| v["name"] = "\n ".into()).unwrap();
        assert_eq!(unnamed.name, "Без названия");
    }

    #[test]
    fn colors_parse() {
        assert_eq!(Color::parse(" #FFF "), Some(Color::hex(0xffffff)));
        assert_eq!(Color::parse("bd93f9"), Some(Color::hex(0xbd93f9)));
        for bad in ["", "#", "#ff", "#gggggg", "+fffff", "#1234567", "ффф"] {
            assert_eq!(Color::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn built_in_themes_are_readable() {
        for theme in built_in() {
            let contrast = theme.colors.lowest_contrast();
            assert!(contrast >= MIN_CONTRAST, "{}: {contrast:.2}", theme.name);
            let accent = theme.colors.accent;
            assert!(
                accent.contrast(accent.readable_text()) >= MIN_CONTRAST,
                "{}",
                theme.name
            );
        }
    }
}
