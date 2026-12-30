//! Remote paths, shell quoting and local file names. Pure functions.

use std::collections::HashSet;

/// Quotes a path for a POSIX shell (bash, zsh, ksh), ready to be typed into a
/// terminal. A name starting with `-` gets `./` so it is not read as an option.
///
/// Control characters (newlines, escape sequences) would be acted on by the
/// shell's line editor even inside quotes, so such a path is written in the
/// `$'…'` form, which contains printable characters only.
pub fn shell_quote(path: &str) -> String {
    if path.is_empty() {
        return "''".into();
    }
    let path = match path.starts_with('-') {
        true => format!("./{path}"),
        false => path.to_string(),
    };
    if path.chars().any(char::is_control) {
        let mut out = String::from("$'");
        for c in path.chars() {
            match c {
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\'' => out.push_str("\\'"),
                '\\' => out.push_str("\\\\"),
                // History expansion in an interactive shell.
                '!' => out.push_str("\\x21"),
                c if c.is_control() => {
                    let mut buffer = [0; 4];
                    for byte in c.encode_utf8(&mut buffer).bytes() {
                        out.push_str(&format!("\\x{byte:02x}"));
                    }
                }
                c => out.push(c),
            }
        }
        out.push('\'');
        return out;
    }
    let plain = |c: char| c.is_alphanumeric() || "/._-+=,@:%".contains(c);
    if path.chars().all(plain) {
        return path;
    }
    format!("'{}'", path.replace('\'', "'\\''"))
}

/// The command that moves a shell into `directory`.
pub fn cd_command(directory: &str) -> String {
    format!("cd {}", shell_quote(directory))
}

/// Joins a remote folder and a name.
pub fn join(dir: &str, name: &str) -> String {
    match dir.ends_with('/') {
        true => format!("{dir}{name}"),
        false => format!("{dir}/{name}"),
    }
}

/// The folder that holds `path`; `/` is its own parent.
pub fn parent(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => "/",
        Some(at) => &trimmed[..at],
    }
}

/// The folders on the way to `path` with the names to show, `/` first.
pub fn trail(path: &str) -> Vec<(String, String)> {
    let mut steps = vec![("/".to_string(), "/".to_string())];
    for name in path.split('/').filter(|name| !name.is_empty()) {
        let full = join(&steps[steps.len() - 1].0, name);
        steps.push((full, name.to_string()));
    }
    steps
}

pub fn file_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    &trimmed[trimmed.rfind('/').map_or(0, |at| at + 1)..]
}

/// Whether `path` is `dir` or lies inside it.
pub fn is_within(path: &str, dir: &str) -> bool {
    path == dir
        || path
            .strip_prefix(dir)
            .is_some_and(|rest| dir.ends_with('/') || rest.starts_with('/'))
}

/// Turns what was typed into the path field into an absolute, tidy path.
pub fn resolve(input: &str, current: &str, home: &str) -> String {
    let input = input.trim();
    let joined = if input.is_empty() {
        current.to_string()
    } else if input == "~" {
        home.to_string()
    } else if let Some(rest) = input.strip_prefix("~/") {
        join(home, rest)
    } else if input.starts_with('/') {
        input.to_string()
    } else {
        join(current, input)
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!("/{}", parts.join("/"))
}

/// Checks a name typed for a new or renamed item on the server.
pub fn check_remote_name(name: &str) -> Result<(), &'static str> {
    match name {
        "" => Err(t!("Имя не может быть пустым")),
        "." | ".." => Err(t!("Такое имя использовать нельзя")),
        _ if name.contains('/') => Err(t!("В имени не может быть «/»")),
        _ if name.contains('\0') => Err(t!("Такое имя использовать нельзя")),
        _ if name.len() > 255 => Err(t!("Слишком длинное имя")),
        _ => Ok(()),
    }
}

/// A name from the server made safe to create on this computer: a single path
/// component that Windows accepts and that cannot point anywhere else.
pub fn safe_local_name(name: &str) -> String {
    const LIMIT: usize = 200;
    // Bidirectional overrides disguise the real extension.
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let mut out: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if hidden(c) => '_',
            c => c,
        })
        .collect();
    if out.chars().count() > LIMIT {
        let (stem, ext) = split_extension(&out);
        let ext: String = ext.chars().take(20).collect();
        let keep = LIMIT - ext.chars().count();
        out = stem.chars().take(keep).collect::<String>() + &ext;
    }
    // Windows silently drops trailing dots and spaces; `..` disappears with them.
    let trimmed = out.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return "file".into();
    }
    let mut out = trimmed.to_string();
    if is_device_name(&out) {
        out.insert(0, '_');
    }
    out
}

/// `CON`, `NUL`, `COM1` and the rest are devices on Windows, with any extension.
pub(crate) fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let stem = stem.to_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let numbered = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    numbered.is_some_and(|n| {
        let mut chars = n.chars();
        matches!(chars.next(), Some('0'..='9' | '¹' | '²' | '³')) && chars.next().is_none()
    })
}

/// `archive.tar.gz` is `archive` and `.tar.gz`; `.env` has no extension.
fn split_extension(name: &str) -> (&str, &str) {
    let Some(mut at) = name.rfind('.').filter(|at| *at > 0) else {
        return (name, "");
    };
    if let Some(tar) = name[..at].strip_suffix(".tar")
        && !tar.is_empty()
    {
        at = tar.len();
    }
    name.split_at(at)
}

/// `name (2).ext`, `name (3).ext`… — the first one `taken` refuses no more.
pub fn unique_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    let (stem, ext) = split_extension(name);
    (2..)
        .map(|n| format!("{stem} ({n}){ext}"))
        .find(|candidate| !taken(candidate))
        .expect("an endless range")
}

/// Hands out local names in one folder that differ even ignoring case.
#[derive(Default)]
pub struct LocalNames(HashSet<String>);

impl LocalNames {
    pub fn claim(&mut self, remote: &str, exists: impl Fn(&str) -> bool) -> String {
        let safe = safe_local_name(remote);
        let name = unique_name(&safe, |n| self.0.contains(&n.to_lowercase()) || exists(n));
        self.0.insert(name.to_lowercase());
        name
    }
}

/// A file size as shown next to a name: `812 Б`, `18 КБ`, `1,4 МБ`.
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = [
        mark!("Б"),
        mark!("КБ"),
        mark!("МБ"),
        mark!("ГБ"),
        mark!("ТБ"),
    ];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1023.5 && unit + 1 < UNITS.len() {
        value /= 1024.;
        unit += 1;
    }
    if unit == 0 || value >= 9.95 {
        format!("{value:.0} {}", boxfish_lang::get(UNITS[unit]))
    } else {
        let text = format!("{value:.1}");
        let text = text.strip_suffix(".0").unwrap_or(&text);
        format!(
            "{} {}",
            boxfish_lang::decimal(text),
            boxfish_lang::get(UNITS[unit])
        )
    }
}

/// When a file was changed: `сегодня 05:29`, `вчера 23:58`, `19.12.26 23:59`.
pub fn when_text(seconds: i64, now: &jiff::ZonedDateTime) -> String {
    let Ok(time) = jiff::Timestamp::from_second(seconds) else {
        return String::new();
    };
    let time = time.to_zoned_datetime(now.time_zone().clone());
    let today = now.date();
    let format = if time.date() == today {
        t!("сегодня %H:%M")
    } else if today.yesterday().is_ok_and(|day| day == time.date()) {
        t!("вчера %H:%M")
    } else {
        t!("%d.%m.%y %H:%M")
    };
    time.strftime(format).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quoting() {
        assert_eq!(shell_quote("/srv/shop/app.ts"), "/srv/shop/app.ts");
        assert_eq!(shell_quote("/srv/мой сайт"), "'/srv/мой сайт'");
        assert_eq!(shell_quote("/a/it's"), r"'/a/it'\''s'");
        assert_eq!(shell_quote(r#"/a/"b""#), r#"'/a/"b"'"#);
        assert_eq!(shell_quote("/a/$HOME;rm -rf `x`"), "'/a/$HOME;rm -rf `x`'");
        assert_eq!(shell_quote("~/x"), "'~/x'");
        assert_eq!(shell_quote("-rf"), "./-rf");
        assert_eq!(shell_quote("-a b"), "'./-a b'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a\nrm -rf /\n"), r"$'a\nrm -rf /\n'");
        assert_eq!(
            shell_quote("a\u{3}\u{1b}[201~'!\\"),
            r"$'a\x03\x1b[201~\'\x21\\'"
        );
        assert_eq!(cd_command("/srv/a b"), "cd '/srv/a b'");
        for nasty in ["a\nb", "\r", "\u{1b}", "x\u{7f}", "a\u{85}b"] {
            assert!(
                !shell_quote(nasty).chars().any(char::is_control),
                "{nasty:?}"
            );
        }
    }

    #[test]
    fn local_names_cannot_escape_or_hit_devices() {
        for (from, to) in [
            ("report.txt", "report.txt"),
            ("..", "file"),
            (".", "file"),
            ("", "file"),
            (".. ", "file"),
            ("../../etc/passwd", ".._.._etc_passwd"),
            (r"..\..\boot.ini", ".._.._boot.ini"),
            ("C:\\x", "C__x"),
            ("a:b", "a_b"),
            ("what?*<>|\"", "what______"),
            ("tab\there", "tab_here"),
            ("name. . ", "name"),
            ("con", "_con"),
            ("NUL.tar.gz", "_NUL.tar.gz"),
            ("Com1 .log", "_Com1 .log"),
            ("lpt²", "_lpt²"),
            ("com10", "com10"),
            ("console", "console"),
            ("exe\u{202e}txt.sh", "exe_txt.sh"),
            (".env", ".env"),
        ] {
            assert_eq!(safe_local_name(from), to, "{from:?}");
        }
        let long = format!("{}.tar.gz", "я".repeat(400));
        let safe = safe_local_name(&long);
        assert_eq!(safe.chars().count(), 200);
        assert!(safe.ends_with(".tar.gz"));
    }

    #[test]
    fn unique_names_keep_extensions() {
        let taken = ["a.txt", "a (2).txt", ".env", "x.tar.gz"];
        let is_taken = |n: &str| taken.contains(&n);
        assert_eq!(unique_name("a.txt", is_taken), "a (3).txt");
        assert_eq!(unique_name(".env", is_taken), ".env (2)");
        assert_eq!(unique_name("x.tar.gz", is_taken), "x (2).tar.gz");
        assert_eq!(unique_name("free", is_taken), "free");

        let mut names = LocalNames::default();
        assert_eq!(names.claim("Readme", |_| false), "Readme");
        assert_eq!(names.claim("README", |_| false), "README (2)");
        assert_eq!(names.claim("a:b", |_| false), "a_b");
        assert_eq!(names.claim("a?b", |_| false), "a_b (2)");
    }

    #[test]
    fn remote_paths() {
        assert_eq!(parent("/a/b"), "/a");
        assert_eq!(parent("/a"), "/");
        assert_eq!(parent("/"), "/");
        assert_eq!(file_name("/a/b"), "b");
        assert!(is_within("/a/b", "/a"));
        assert!(is_within("/a", "/a"));
        assert!(is_within("/a", "/"));
        assert!(!is_within("/ab", "/a"));
        assert_eq!(resolve("~/x", "/srv", "/home/u"), "/home/u/x");
        assert_eq!(resolve("../x/./y//", "/srv/app", "/h"), "/srv/x/y");
        assert_eq!(resolve("/../..", "/srv", "/h"), "/");
        assert_eq!(resolve("  ", "/srv", "/h"), "/srv");
    }

    #[test]
    fn sizes_and_counts() {
        assert_eq!(size_text(0), "0 Б");
        assert_eq!(size_text(1023), "1023 Б");
        assert_eq!(size_text(1024), "1 КБ");
        assert_eq!(size_text(1500), "1,5 КБ");
        assert_eq!(size_text(18 * 1024), "18 КБ");
        assert_eq!(size_text(240 * 1024 * 1024), "240 МБ");
        assert_eq!(plural!(1, "объект", "объекта", "объектов"), "1 объект");
        assert_eq!(plural!(11, "объект", "объекта", "объектов"), "11 объектов");
        assert_eq!(plural!(23, "объект", "объекта", "объектов"), "23 объекта");
    }

    #[test]
    fn dates_of_files_read_naturally() {
        let now: jiff::ZonedDateTime = "2026-01-01T00:30[UTC]".parse().unwrap();
        let at = |back: i64| when_text(now.timestamp().as_second() - back, &now);
        assert_eq!(at(60), "сегодня 00:29");
        assert_eq!(at(3600), "вчера 23:30");
        assert_eq!(at(25 * 3600), "30.12.25 23:30");
        // A clock ahead of ours is no reason to lie about the day.
        assert_eq!(at(-24 * 3600), "02.01.26 00:30");
    }
}
