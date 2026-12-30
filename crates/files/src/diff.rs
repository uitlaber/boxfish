//! What a file on the server would lose and gain, line by line, for a person
//! to look at before it happens.

use crate::paths::size_text;
use gpui_kit::{
    component::{ActiveTheme as _, h_flex, v_flex},
    prelude::FluentBuilder as _,
    *,
};
use similar::{Algorithm, ChangeTag, TextDiff};
use std::time::Duration;

/// Larger files are not compared.
const LIMIT: usize = 2 * 1024 * 1024;
/// Unchanged lines around a change.
const CONTEXT: usize = 3;
const SHOWN_LINES: usize = 400;
const SHOWN_CHARS: usize = 600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Same,
    Added,
    Removed,
    /// Unchanged lines left out.
    Gap,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Line {
    pub kind: Kind,
    /// In the new file, or in the old one for a removed line.
    pub number: usize,
    pub text: SharedString,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Diff {
    pub lines: Vec<Line>,
    pub added: usize,
    pub removed: usize,
    /// What the lines do not tell.
    pub notes: Vec<SharedString>,
}

/// The whole file as text for the eyes, and whether it was UTF-8.
fn readable(data: &[u8]) -> Option<(String, bool)> {
    if data.contains(&0) {
        return None;
    }
    match std::str::from_utf8(data) {
        Ok(text) => Some((text.to_string(), true)),
        Err(_) => Some((String::from_utf8_lossy(data).into_owned(), false)),
    }
}

fn endings(text: &str) -> &'static str {
    let lines = text.matches('\n').count();
    match text.matches("\r\n").count() {
        _ if lines == 0 => "",
        0 => "LF",
        crlf if crlf == lines => "CRLF",
        _ => t!("смешанные"),
    }
}

/// Keeps a line on screen what it is in the file: nothing in it may move the
/// cursor or reorder the letters.
fn shown(line: &str) -> SharedString {
    let line = line.trim_end_matches(['\n', '\r']);
    let mut out = String::with_capacity(line.len());
    for (at, c) in line.chars().enumerate() {
        match c {
            _ if at == SHOWN_CHARS => {
                out.push('…');
                break;
            }
            '\t' => out.push_str("    "),
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => out.push('\u{fffd}'),
            c if c.is_control() => out.push('\u{fffd}'),
            c => out.push(c),
        }
    }
    out.into()
}

pub(crate) fn compare(old: &[u8], new: &[u8]) -> Diff {
    let mut diff = Diff::default();
    let sizes = t!(
        "Было {}, станет {}.",
        size_text(old.len() as u64),
        size_text(new.len() as u64)
    );
    if old == new {
        diff.notes.push(t!("Файлы одинаковые.").into());
        return diff;
    }
    if old.len().max(new.len()) > LIMIT {
        let text = t!(
            "Файл слишком большой, чтобы показать изменения. {sizes}",
            sizes = sizes
        );
        diff.notes.push(text.into());
        return diff;
    }
    let (Some((old_text, old_utf8)), Some((new_text, new_utf8))) = (readable(old), readable(new))
    else {
        let text = t!(
            "Это не текст, показать изменения нельзя. {sizes}",
            sizes = sizes
        );
        diff.notes.push(text.into());
        return diff;
    };
    if !old_utf8 || !new_utf8 {
        diff.notes.push(
            t!(
                "Файл не в UTF-8: часть букв здесь может быть заменена на «\u{fffd}». Запишется он \
             байт в байт."
            )
            .into(),
        );
    }
    let (before, after) = (endings(&old_text), endings(&new_text));
    if before != after && !before.is_empty() && !after.is_empty() {
        let text = t!(
            "Во всём файле меняются концы строк: {before} → {after}.",
            before = before,
            after = after
        );
        diff.notes.push(text.into());
    }
    let bom = |text: &str| text.starts_with('\u{feff}');
    match (bom(&old_text), bom(&new_text)) {
        (true, false) => diff
            .notes
            .push(t!("Метка UTF-8 в начале файла пропадёт.").into()),
        (false, true) => diff
            .notes
            .push(t!("В начале файла появится метка UTF-8.").into()),
        _ => {}
    }
    // Told above; every line would differ because of them.
    let plain = |text: &str| text.trim_start_matches('\u{feff}').replace("\r\n", "\n");
    let (old_text, new_text) = (plain(&old_text), plain(&new_text));
    let ends = |text: &str| text.is_empty() || text.ends_with('\n');
    match (ends(&old_text), ends(&new_text)) {
        (true, false) => diff
            .notes
            .push(t!("В конце файла не будет перевода строки.").into()),
        (false, true) => diff
            .notes
            .push(t!("В конце файла появится перевод строки.").into()),
        _ => {}
    }
    let full = |text: &str| match ends(text) {
        true => text.to_string(),
        false => format!("{text}\n"),
    };
    let (old_text, new_text) = (full(&old_text), full(&new_text));
    let changes = TextDiff::configure()
        .algorithm(Algorithm::Myers)
        // Two unrelated files: a rougher answer is better than waiting.
        .timeout(Duration::from_secs(2))
        .diff_lines(&old_text, &new_text);
    for change in changes.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => diff.added += 1,
            ChangeTag::Delete => diff.removed += 1,
            ChangeTag::Equal => {}
        }
    }
    let mut left_out = 0;
    let mut next = 0;
    for group in changes.grouped_ops(CONTEXT) {
        let start = group.first().map_or(0, |op| op.new_range().start);
        if start > next {
            diff.lines.push(Line {
                kind: Kind::Gap,
                number: 0,
                text: "…".into(),
            });
        }
        for op in &group {
            next = op.new_range().end;
            for change in changes.iter_changes(op) {
                let (kind, index) = match change.tag() {
                    ChangeTag::Equal => (Kind::Same, change.new_index()),
                    ChangeTag::Insert => (Kind::Added, change.new_index()),
                    ChangeTag::Delete => (Kind::Removed, change.old_index()),
                };
                if diff.lines.len() >= SHOWN_LINES {
                    left_out += 1;
                    continue;
                }
                diff.lines.push(Line {
                    kind,
                    number: index.unwrap_or(0) + 1,
                    text: shown(change.value()),
                });
            }
        }
    }
    if left_out > 0 {
        let lines = plural!(left_out, "строка", "строки", "строк");
        diff.notes
            .push(t!("Здесь показано не всё, ещё {lines}.", lines = lines).into());
    }
    if diff.lines.is_empty() && diff.notes.is_empty() {
        diff.notes
            .push(t!("Отличаются только концы некоторых строк.").into());
    }
    diff
}

impl Diff {
    /// "+2 −1" for the title.
    pub fn counts(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        (self.added + self.removed > 0).then(|| {
            h_flex()
                .flex_none()
                .gap_2()
                .font_weight(FontWeight::NORMAL)
                .text_size(px(13.))
                .child(
                    div()
                        .text_color(cx.theme().success)
                        .child(format!("+{}", self.added)),
                )
                .child(
                    div()
                        .text_color(cx.theme().danger)
                        .child(format!("−{}", self.removed)),
                )
        })
    }

    pub fn view(&self, window: &Window, cx: &App) -> AnyElement {
        let theme = cx.theme();
        let height = (window.viewport_size().height * 0.45).min(px(380.));
        let rows = self.lines.iter().map(|line| {
            let (sign, ground) = match line.kind {
                Kind::Added => ("+", Some(theme.success.opacity(0.16))),
                Kind::Removed => ("−", Some(theme.danger.opacity(0.16))),
                Kind::Same | Kind::Gap => ("", None),
            };
            let number = match line.kind {
                Kind::Gap => String::new(),
                _ => line.number.to_string(),
            };
            h_flex()
                .w_full()
                .items_start()
                .when_some(ground, |this, ground| this.bg(ground))
                .child(
                    div()
                        .flex_none()
                        .w(px(44.))
                        .pr_2()
                        .text_right()
                        .text_color(theme.muted_foreground)
                        .child(number),
                )
                .child(div().flex_none().w(px(16.)).child(sign))
                // Long lines go on below: nothing is hidden at the edge.
                .child(div().flex_1().min_w_0().pr_2().child(line.text.clone()))
        });
        v_flex()
            .gap_2()
            .when(!self.lines.is_empty(), |this| {
                this.child(
                    div()
                        .id("diff")
                        .test_support()
                        .max_h(height)
                        .overflow_y_scroll()
                        .border_1()
                        .border_color(theme.border)
                        .rounded(px(6.))
                        .py_1()
                        .font_family(theme.mono_font_family.clone())
                        .text_size(px(12.5))
                        .child(v_flex().children(rows)),
                )
            })
            .children(self.notes.iter().map(|note| {
                div()
                    .text_size(px(13.))
                    .text_color(theme.muted_foreground)
                    .child(note.clone())
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    // Not `*`: GPUI's own `test` macro would come along.
    use super::{Diff, Kind, LIMIT, SHOWN_CHARS, SHOWN_LINES, compare};

    fn lines(diff: &Diff) -> Vec<String> {
        diff.lines
            .iter()
            .map(|line| {
                let sign = match line.kind {
                    Kind::Same => ' ',
                    Kind::Added => '+',
                    Kind::Removed => '-',
                    Kind::Gap => return "…".into(),
                };
                format!("{sign}{} {}", line.number, line.text)
            })
            .collect()
    }

    #[test]
    fn shows_what_changed_with_a_little_around_it() {
        let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        let new = old
            .replace("line 10\n", "ten\nand more\n")
            .replace("line 20\n", "");
        let diff = compare(old.as_bytes(), new.as_bytes());
        assert_eq!((diff.added, diff.removed), (2, 2));
        assert_eq!(
            lines(&diff),
            [
                "…",
                " 7 line 7",
                " 8 line 8",
                " 9 line 9",
                "-10 line 10",
                "+10 ten",
                "+11 and more",
                " 12 line 11",
                " 13 line 12",
                " 14 line 13",
                "…",
                " 18 line 17",
                " 19 line 18",
                " 20 line 19",
                "-20 line 20",
            ]
        );
        assert!(diff.notes.is_empty());
    }

    #[test]
    fn tells_what_the_lines_do_not_show() {
        let notes = |old: &[u8], new: &[u8]| {
            let diff = compare(old, new);
            (diff.lines.len(), diff.notes.join(" "))
        };
        let (lines, note) = notes(b"a\r\nb\r\n", b"a\nb\n");
        assert_eq!(lines, 0);
        assert!(note.contains("CRLF → LF"), "{note}");
        assert!(notes(b"a\n", b"a").1.contains("не будет перевода"));
        assert!(notes(b"a", b"\xef\xbb\xbfa").1.contains("появится метка"));
        assert!(notes(b"a\0", b"b").1.contains("не текст"));
        assert!(notes(b"a\r\nb\nc\n", b"a\nb\r\nc\n").1.contains("концы"));
        assert!(notes(b"a", b"a").1.contains("одинаковые"));
        let (lines, note) = notes("при".as_bytes(), b"\xef\xf0\xe8");
        assert_eq!(lines, 2);
        assert!(note.contains("не в UTF-8"));
        let big = vec![b'a'; LIMIT + 1];
        assert!(notes(b"a", &big).1.contains("слишком большой"));
    }

    #[test]
    fn nothing_in_a_line_plays_tricks() {
        let long = "x".repeat(SHOWN_CHARS + 50);
        let new = format!("a\x1b[2Jb\u{202e}c\td\n{long}\n");
        let diff = compare(b"", new.as_bytes());
        assert_eq!(diff.lines[0].text, "a\u{fffd}[2Jb\u{fffd}c    d");
        assert_eq!(diff.lines[1].text.chars().count(), SHOWN_CHARS + 1);
        let many = "y\n".repeat(SHOWN_LINES + 21);
        let diff = compare(b"", many.as_bytes());
        assert_eq!(diff.lines.len(), SHOWN_LINES);
        assert_eq!(diff.added, SHOWN_LINES + 21);
        assert!(diff.notes[0].contains("21 строка"), "{}", diff.notes[0]);
    }
}
