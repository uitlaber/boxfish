//! The languages of Boxfish. The code holds the Russian text, which is also
//! the key; every other language is a JSON file from Russian to its own text.
//!
//! - `t!("Текст")` is a `&'static str`, `t!("Тема «{}»", name)` a `String`.
//!   Names work too: `t!("{host}: {error}", host = host, error = error)`.
//! - `plural!(n, "файл", "файла", "файлов")` is `3 файла`.
//! - `mark!("Текст")` marks a text in a constant; `get` gives it when shown.
//! - `t!("Вход##folder")` is a word that other languages call differently here.
//! - `not_text!("йцукен")` is Cyrillic nobody translates.
//!
//! A test reads the sources: a Russian text outside these macros, or without
//! a translation, fails it. To add a language, add a file and a [`Language`].

use std::cell::Cell;
use std::collections::HashMap;
use std::fmt::{Display, Write};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Language {
    Russian,
    English,
}

impl Language {
    pub const ALL: [Self; 2] = [Self::Russian, Self::English];

    /// What the language calls itself: a person finds their own in any list.
    pub fn name(self) -> &'static str {
        match self {
            Self::Russian => "Русский",
            Self::English => "English",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Russian => "ru",
            Self::English => "en",
        }
    }

    /// The language with this code. Any other code, also an empty one, means
    /// the language of the system.
    pub fn chosen(code: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|language| language.code() == code)
            .unwrap_or_else(Self::of_system)
    }

    /// The first language of the system Boxfish speaks, or English.
    pub fn of_system() -> Self {
        // Asking the system is not free, and the answer is needed on every draw.
        static SYSTEM: LazyLock<Language> =
            LazyLock::new(|| Language::first_of(sys_locale::get_locales()));
        *SYSTEM
    }

    fn first_of(locales: impl IntoIterator<Item = String>) -> Self {
        locales
            .into_iter()
            .find_map(|locale| {
                let code = locale.split(['-', '_', '.']).next()?.to_ascii_lowercase();
                Self::ALL
                    .into_iter()
                    .find(|language| language.code() == code)
            })
            .unwrap_or(Self::English)
    }
}

type Table = HashMap<&'static str, &'static str>;

static ENGLISH: LazyLock<Table> = LazyLock::new(|| read(include_str!("en.json")));

fn read(file: &str) -> Table {
    let texts: HashMap<String, String> =
        serde_json::from_str(file).expect("a language file is a JSON object of texts");
    // Kept for as long as the program runs, so a text is a plain reference.
    texts
        .into_iter()
        .map(|(key, text)| (&*key.leak(), &*text.leak()))
        .collect()
}

static CHOSEN: AtomicU8 = AtomicU8::new(0);

thread_local! {
    static HERE: Cell<Option<Language>> = const { Cell::new(None) };
}

pub fn language() -> Language {
    HERE.get()
        .unwrap_or_else(|| Language::ALL[usize::from(CHOSEN.load(Ordering::Relaxed))])
}

/// Changes the language of the whole program, or of this thread only while a
/// [`Here`] lives. Texts already made stay as they are; Russian until the
/// first call.
pub fn set_language(language: Language) {
    if HERE.get().is_some() {
        HERE.set(Some(language));
        return;
    }
    let at = Language::ALL.iter().position(|l| *l == language);
    CHOSEN.store(at.unwrap_or_default() as u8, Ordering::Relaxed);
}

/// Its own language for this thread, for tests that run side by side.
#[must_use = "the language changes back when this is dropped"]
pub struct Here(Option<Language>);

impl Here {
    pub fn new(language: Language) -> Self {
        Self(HERE.replace(Some(language)))
    }
}

impl Drop for Here {
    fn drop(&mut self) {
        HERE.set(self.0);
    }
}

/// The text in the current language; one without a translation comes back as
/// it is, which also suits names given by people.
pub fn get(text: &'static str) -> &'static str {
    match language() {
        Language::Russian => plain(text),
        Language::English => ENGLISH.get(text).copied().unwrap_or(plain(text)),
    }
}

/// `Вход##folder` tells apart two uses of one Russian word; nobody sees the end.
fn plain(text: &'static str) -> &'static str {
    text.split_once("##").map_or(text, |(text, _)| text)
}

/// `1.4` as the language writes it.
pub fn decimal(number: &str) -> String {
    match language() {
        Language::Russian => number.replace('.', ","),
        Language::English => number.to_string(),
    }
}

/// Puts the values into `{}`, `{0}` and `{name}` of a text.
#[doc(hidden)]
pub fn fill(text: &'static str, values: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(text.len() + 16 * values.len());
    let (mut rest, mut next) = (get(text), 0);
    while let Some(at) = rest.find(['{', '}']) {
        out.push_str(&rest[..at]);
        let brace = &rest[at..at + 1];
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix(brace) {
            out.push_str(brace);
            rest = after;
            continue;
        }
        let Some((name, after)) = rest.split_once('}') else {
            break;
        };
        rest = after;
        let value = if name.is_empty() {
            next += 1;
            values.get(next - 1)
        } else if let Ok(at) = name.parse::<usize>() {
            values.get(at)
        } else {
            values.iter().find(|(known, _)| *known == name)
        };
        if let Some((_, value)) = value {
            let _ = write!(out, "{value}");
        }
    }
    out.push_str(rest);
    out
}

/// The form of a word that goes with `n`.
#[doc(hidden)]
pub fn form(n: u64, key: &'static str) -> &'static str {
    let forms = get(key);
    let at = match language() {
        Language::Russian => match (n % 10, n % 100) {
            (1, rest) if rest != 11 => 0,
            (2..=4, rest) if !(12..=14).contains(&rest) => 1,
            _ => 2,
        },
        Language::English => usize::from(n != 1),
    };
    forms.split('|').nth(at).unwrap_or(forms)
}

#[macro_export]
macro_rules! t {
    ($text:literal $(,)?) => { $crate::get($text) };
    ($text:literal, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::fill($text, &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),+])
    };
    ($text:literal, $($value:expr),+ $(,)?) => {
        $crate::fill($text, &[$(("", &$value as &dyn ::std::fmt::Display)),+])
    };
}

#[macro_export]
macro_rules! plural {
    ($n:expr, $one:literal, $few:literal, $many:literal $(,)?) => {{
        let n = $n;
        format!(
            "{n} {}",
            $crate::form(n as u64, concat!($one, "|", $few, "|", $many))
        )
    }};
}

#[macro_export]
macro_rules! mark {
    ($text:literal) => {
        $text
    };
}

/// Cyrillic that is data, not a text for people.
#[macro_export]
macro_rules! not_text {
    ($text:literal) => {
        $text
    };
}

#[cfg(test)]
mod tests;
