//! One earlier version of a file, to read and not to write: what differs from
//! the server's file, and the whole text of it. Everything stays in memory:
//! versions are kept encrypted and may hold secrets.

use crate::diff::{Diff, compare};
use crate::editor::match_theme;
use crate::paths::size_text;
use gpui_kit::{
    component::{
        ActiveTheme as _, Selectable as _, Sizable as _, Theme,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Editor, EditorState},
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};

/// The most of a version that is put on screen; more would stall the window.
const SHOWN_BYTES: usize = 1024 * 1024;
const SHOWN_LINES: usize = 20_000;
/// Characters of one line.
const SHOWN_CHARS: usize = 5_000;

/// A version made ready for the screen, away from the window's thread.
pub(crate) struct Whole {
    /// `None` for a binary file.
    shown: Option<String>,
    /// The text byte for byte; `None` when it cannot be a text.
    pub exact: Option<SharedString>,
    notes: Vec<SharedString>,
}

impl Whole {
    pub fn new(data: &[u8]) -> Self {
        let mut notes = Vec::new();
        if data.contains(&0) {
            let size = size_text(data.len() as u64);
            notes.push(t!("Это двоичный файл, показать его нельзя. Размер {}.", size).into());
            return Self {
                shown: None,
                exact: None,
                notes,
            };
        }
        let text = String::from_utf8_lossy(data);
        let exact = std::str::from_utf8(data)
            .ok()
            .map(|text| SharedString::from(text.to_string()));
        if exact.is_none() {
            notes.push(
                t!(
                    "Файл не в UTF-8: часть букв здесь заменена на «\u{fffd}», и скопировать \
                     его без искажений нельзя."
                )
                .into(),
            );
        }
        let (shown, cut) = shown(text.trim_start_matches('\u{feff}'));
        if cut {
            notes.push(match exact {
                Some(_) => {
                    t!("Файл большой, здесь показана только часть. «Скопировать» берёт весь текст.")
                        .into()
                }
                None => t!("Файл большой, здесь показана только часть.").into(),
            });
        }
        if data.is_empty() {
            notes.push(t!("Файл пустой.").into());
        }
        Self {
            shown: Some(shown),
            exact,
            notes,
        }
    }
}

/// The start of the text with nothing in it that could move the cursor or
/// reorder the letters, and whether anything was left out.
fn shown(text: &str) -> (String, bool) {
    let mut out = String::with_capacity(text.len().min(SHOWN_BYTES));
    let mut cut = false;
    for (at, line) in text.split_inclusive('\n').enumerate() {
        if at == SHOWN_LINES || out.len() >= SHOWN_BYTES {
            return (out, true);
        }
        let end = line.ends_with('\n');
        let line = line.strip_suffix('\n').unwrap_or(line);
        let line = line.strip_suffix('\r').unwrap_or(line);
        for (column, c) in line.chars().enumerate() {
            if column == SHOWN_CHARS || out.len() >= SHOWN_BYTES {
                out.push('…');
                cut = true;
                break;
            }
            out.push(match c {
                '\t' => c,
                '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => '\u{fffd}',
                c if c.is_control() => '\u{fffd}',
                c => c,
            });
        }
        if end {
            out.push('\n');
        }
    }
    (out, cut)
}

/// How the version differs from what is on the server now.
pub(crate) enum Changes {
    Reading,
    Same,
    Differs(Diff),
    /// Why the server's file cannot be compared.
    Unknown(SharedString),
}

impl Changes {
    /// From the server's file to the version, as going back would change it.
    pub fn between(now: &[u8], old: &[u8]) -> Self {
        match now == old {
            true => Self::Same,
            false => Self::Differs(compare(now, old)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Changes,
    Whole,
}

pub(crate) struct VersionView {
    mode: Mode,
    changes: Changes,
    text: Option<Entity<EditorState>>,
    notes: Vec<SharedString>,
    copied: bool,
    _theme: Subscription,
}

impl VersionView {
    pub fn new(whole: Whole, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = whole.shown.map(|text| {
            cx.new(|cx| {
                EditorState::new(window, cx)
                    .line_number(true)
                    .soft_wrap(true)
                    .default_value(text)
            })
        });
        // The same colors as in the editor, also after a change of theme.
        match_theme(cx);
        let theme = cx.observe_global::<Theme>(|_, cx| match_theme(cx));
        Self {
            _theme: theme,
            mode: Mode::Changes,
            changes: Changes::Reading,
            text,
            notes: whole.notes,
            copied: false,
        }
    }

    pub fn set_changes(&mut self, changes: Changes, cx: &mut Context<Self>) {
        self.changes = changes;
        cx.notify();
    }

    pub fn copy(&mut self, text: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        self.copied = true;
        cx.notify();
    }

    fn tab(&self, id: &'static str, label: &'static str, mode: Mode, cx: &Context<Self>) -> Button {
        Button::new(id)
            .small()
            .label(label)
            .selected(self.mode == mode)
            .when(self.mode == mode, |button| button.primary())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.mode = mode;
                cx.notify();
            }))
    }
}

impl Render for VersionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let line = |text: SharedString| div().text_size(px(13.)).text_color(muted).child(text);
        let counts = match &self.changes {
            Changes::Differs(diff) if self.mode == Mode::Changes => diff.counts(cx),
            _ => None,
        };
        let tabs = h_flex()
            .gap_2()
            .flex_wrap()
            .child(self.tab("version-changes", t!("Изменения"), Mode::Changes, cx))
            .child(self.tab("version-whole", t!("Целиком"), Mode::Whole, cx))
            .children(counts)
            .when(self.copied, |this| {
                this.child(
                    div()
                        .id("version-copied")
                        .test_support()
                        .child(line(t!("Скопировано").into())),
                )
            });
        let body = match self.mode {
            Mode::Changes => match &self.changes {
                Changes::Reading => line(t!("Читаю файл на сервере…").into()).into_any_element(),
                Changes::Same => div()
                    .id("version-same")
                    .test_support()
                    .child(line(
                        t!("Отличий нет: эта версия совпадает с тем, что сейчас на сервере.")
                            .into(),
                    ))
                    .into_any_element(),
                Changes::Unknown(why) => div()
                    .id("version-unknown")
                    .test_support()
                    .child(line(
                        t!("Сравнить с файлом на сервере нельзя: {why}", why = why).into(),
                    ))
                    .into_any_element(),
                Changes::Differs(diff) => v_flex()
                    .gap_2()
                    .child(line(
                        t!("«+» есть в этой версии, «−» есть только в текущем файле.").into(),
                    ))
                    .child(diff.view(window, cx))
                    .into_any_element(),
            },
            Mode::Whole => {
                let height = (window.viewport_size().height * 0.45).min(px(380.));
                v_flex()
                    .gap_2()
                    .children(self.text.as_ref().map(|text| {
                        div()
                            .id("version-text")
                            .test_support()
                            .h(height)
                            .border_1()
                            .border_color(cx.theme().border)
                            .rounded(px(6.))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(12.5))
                            .child(
                                Editor::new(text)
                                    .h(relative(1.))
                                    .readonly(true)
                                    .bordered(false)
                                    .appearance(false),
                            )
                    }))
                    .children(self.notes.iter().cloned().map(line))
                    .into_any_element()
            }
        };
        v_flex().gap_3().child(tabs).child(body)
    }
}

#[cfg(test)]
mod tests {
    // Not `*`: GPUI's own `test` macro would come along.
    use super::{Changes, SHOWN_BYTES, SHOWN_CHARS, SHOWN_LINES, Whole, shown};
    use crate::diff::Kind;

    #[test]
    fn signs_point_from_the_server_to_the_version() {
        let Changes::Differs(diff) = Changes::between(b"now\n", b"old\n") else {
            panic!("they differ");
        };
        let lines: Vec<_> = diff
            .lines
            .iter()
            .map(|line| (line.kind, line.text.to_string()))
            .collect();
        assert_eq!(
            lines,
            [(Kind::Removed, "now".into()), (Kind::Added, "old".into())]
        );
        assert!(matches!(Changes::between(b"a\0", b"a\0"), Changes::Same));
    }

    #[test]
    fn huge_and_strange_files_are_shown_in_part_and_copied_whole() {
        assert_eq!(
            shown("a\r\n\tb\x1b\u{202e}"),
            ("a\n\tb\u{fffd}\u{fffd}".into(), false)
        );
        let (text, cut) = shown(&"x".repeat(SHOWN_CHARS + 1));
        assert_eq!((text.chars().count(), cut), (SHOWN_CHARS + 1, true));
        let (text, cut) = shown(&"y\n".repeat(SHOWN_LINES + 1));
        assert_eq!((text.lines().count(), cut), (SHOWN_LINES, true));
        let (text, cut) = shown(&"0123456789abcdef\n".repeat(SHOWN_BYTES / 16));
        assert!(cut && text.len() < SHOWN_BYTES + 32);

        let big = "y\n".repeat(SHOWN_LINES + 1);
        let whole = Whole::new(big.as_bytes());
        assert_eq!(whole.exact.as_deref(), Some(big.as_str()));
        assert!(whole.notes[0].contains("только часть"));
        assert!(Whole::new(b"a\0b").exact.is_none());
        assert!(Whole::new(b"\xef\xf0").exact.is_none());
    }
}
