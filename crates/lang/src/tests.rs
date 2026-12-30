use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const TABLES: [(&str, &LazyLock<Table>, usize); 1] = [("en.json", &ENGLISH, 2)];

fn russian(text: &str) -> bool {
    text.chars()
        .any(|c| matches!(c, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё'))
}

/// The part of a source that ships: up to its tests, without comments.
/// Every string literal with the code right before it.
fn literals(source: &str) -> Vec<(String, String)> {
    let source = source.replace("\r\n", "\n");
    let end = [
        "#[cfg(test)]\nmod tests {",
        "#[cfg(all(test, windows))]\nmod tests {",
    ]
    .iter()
    .filter_map(|tests| source.find(tests))
    .min()
    .unwrap_or(source.len());
    let chars: Vec<char> = source[..end].chars().collect();
    let (mut found, mut code, mut at) = (Vec::new(), String::new(), 0);
    while at < chars.len() {
        let c = chars[at];
        let next = chars.get(at + 1).copied().unwrap_or(' ');
        if c == '/' && next == '/' {
            while at < chars.len() && chars[at] != '\n' {
                at += 1;
            }
        } else if c == 'r' && (next == '"' || next == '#' && "#\"".contains(chars[at + 2])) {
            let hashes = chars[at + 1..].iter().take_while(|c| **c == '#').count();
            let close: String = std::iter::once('"')
                .chain("#".repeat(hashes).chars())
                .collect();
            let start = at + 2 + hashes;
            let rest: String = chars[start..].iter().collect();
            let text = &rest[..rest.find(&close).expect("a raw string ends")];
            found.push((std::mem::take(&mut code), text.to_string()));
            at = start + text.chars().count() + close.len();
        } else if c == '"' {
            let mut text = String::new();
            at += 1;
            while chars[at] != '"' {
                if chars[at] != '\\' {
                    text.push(chars[at]);
                    at += 1;
                    continue;
                }
                at += 1;
                match chars[at] {
                    'n' => text.push('\n'),
                    'r' => text.push('\r'),
                    't' => text.push('\t'),
                    '\n' => {
                        while chars[at + 1].is_whitespace() {
                            at += 1;
                        }
                    }
                    'u' => {
                        let hex: String =
                            chars[at + 2..].iter().take_while(|c| **c != '}').collect();
                        text.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                        at += hex.len() + 2;
                    }
                    other => text.push(other),
                }
                at += 1;
            }
            at += 1;
            found.push((std::mem::take(&mut code), text));
        } else if c == '\'' && (next == '\\' || chars.get(at + 2) == Some(&'\'')) {
            // A character, maybe a quote; a lifetime has no second mark.
            at += if next == '\\' { 3 } else { 2 };
            while chars[at] != '\'' {
                at += 1;
            }
            at += 1;
            code.push('_');
        } else {
            code.push(c);
            at += 1;
        }
    }
    found
}

fn sources(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "fixtures" {
                sources(&path, found);
            }
        } else if name.ends_with(".rs") && !name.ends_with("tests.rs") {
            found.push(path);
        }
    }
}

/// The texts of the program, and Russian that escaped the macros.
fn texts() -> (BTreeMap<String, PathBuf>, Vec<String>) {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for krate in std::fs::read_dir(crates).unwrap() {
        let krate = krate.unwrap().path();
        if krate.join("src").is_dir() && !krate.ends_with("lang") {
            sources(&krate.join("src"), &mut files);
        }
    }
    assert!(files.len() > 60, "the sources are there");
    let (mut texts, mut loose) = (BTreeMap::new(), Vec::new());
    for file in files {
        let source = std::fs::read_to_string(&file).unwrap();
        let mut forms = Vec::new();
        for (before, text) in literals(&source) {
            let before = before.trim();
            let called = |name: &str| {
                before
                    .strip_suffix(name)
                    .is_some_and(|rest| !rest.ends_with(|c: char| c.is_alphanumeric() || c == '_'))
            };
            // `plural!(n, "a", "b", "c")` holds one key in three literals.
            if !forms.is_empty() && before == "," {
                forms.push(text);
                if forms.len() == 3 {
                    texts.insert(std::mem::take(&mut forms).join("|"), file.clone());
                }
                continue;
            }
            let plural = before.rfind("plural!(").map(|at| &before[at..]);
            if plural.is_some_and(|code| code.ends_with(',') && !code.contains(';')) {
                forms = vec![text];
            } else if called("t!(") || called("mark!(") {
                texts.insert(text, file.clone());
            } else if russian(&text) && !called("not_text!(") {
                loose.push(format!("{}: {text}", file.display()));
            }
        }
    }
    (texts, loose)
}

/// The places for values, sorted: a translation may move them.
fn places(text: &str) -> Vec<&str> {
    let mut places: Vec<_> = text
        .split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}'))
        .map(|(name, _)| name)
        .collect();
    places.sort_unstable();
    places
}

#[test]
fn every_text_is_translated() {
    let (texts, loose) = texts();
    assert!(texts.len() > 900, "only {} texts were found", texts.len());
    assert!(
        loose.is_empty(),
        "Russian outside t!, mark! and plural!:\n{}",
        loose.join("\n")
    );
    for (file, table, forms) in TABLES {
        let mut wrong = Vec::new();
        for (text, source) in &texts {
            match table.get(text.as_str()) {
                None => wrong.push(format!("no translation: {text:?} ({})", source.display())),
                Some(other) if russian(other) => wrong.push(format!("still Russian: {other:?}")),
                Some(other) if places(other) != places(text) => {
                    wrong.push(format!("other values: {text:?} and {other:?}"))
                }
                Some(other) if text.contains('|') && other.split('|').count() != forms => {
                    wrong.push(format!("not {forms} forms: {other:?}"))
                }
                Some(_) => {}
            }
        }
        let used: BTreeSet<&str> = texts.keys().map(String::as_str).collect();
        wrong.extend(
            table
                .keys()
                .filter(|key| !used.contains(*key))
                .map(|key| format!("nobody uses: {key:?}")),
        );
        assert!(wrong.is_empty(), "{file}:\n{}", wrong.join("\n"));
    }
}

#[test]
fn texts_take_their_values() {
    let here = Here::new(Language::Russian);
    assert_eq!(t!("Удалить «{}»?", "a{b}"), "Удалить «a{b}»?");
    assert_eq!(t!("Вход##folder"), "Вход");
    assert_eq!(t!("нет такого перевода"), "нет такого перевода");
    assert_eq!(
        fill("{b}, {a}, {{{0}}}", &[("a", &1), ("b", &2)]),
        "2, 1, {1}"
    );
    assert_eq!(fill("{} {} {", &[("", &1)]), "1  ");
    let words = |n: usize| plural!(n, "объект", "объекта", "объектов");
    assert_eq!(
        [1, 2, 5, 11, 21, 112].map(words),
        [
            "1 объект",
            "2 объекта",
            "5 объектов",
            "11 объектов",
            "21 объект",
            "112 объектов"
        ]
    );
    assert_eq!(decimal("1.4"), "1,4");

    set_language(Language::English);
    assert_eq!(t!("Удалить «{}»?", "db"), "Delete “db”?");
    assert_eq!(t!("Вход##folder"), "Enter");
    assert_eq!(t!("нет такого перевода"), "нет такого перевода");
    assert_eq!([1, 2, 21].map(words), ["1 item", "2 items", "21 items"]);
    assert_eq!(decimal("1.4"), "1.4");
    drop(here);
    // A test's own language never leaves it.
    assert_eq!(language(), Language::Russian);
}

#[test]
fn the_system_chooses_among_known_languages() {
    let first = |locales: &[&str]| Language::first_of(locales.iter().map(|l| l.to_string()));
    assert_eq!(first(&["ru-RU"]), Language::Russian);
    assert_eq!(first(&["de-DE", "ru-RU", "en-US"]), Language::Russian);
    assert_eq!(first(&["en_GB.UTF-8", "ru"]), Language::English);
    assert_eq!(first(&["de-DE"]), Language::English);
    assert_eq!(first(&[]), Language::English);
    for language in Language::ALL {
        assert_eq!(Language::chosen(language.code()), language);
    }
    assert_eq!(Language::chosen("xx"), Language::of_system());
}
