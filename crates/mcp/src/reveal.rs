//! Makes characters a person cannot see visible, so a request shown for
//! approval cannot hide what it really does.

/// Text prepared for showing to a person.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Revealed {
    /// Every control or invisible character is replaced by a `⟦NAME⟧` mark.
    pub text: String,
    /// The original had characters that are suspicious in a command or a
    /// path: anything replaced, including line breaks.
    pub hidden: bool,
}

fn mark(c: char) -> Option<&'static str> {
    Some(match c {
        '\n' => "LF",
        '\r' => "CR",
        '\t' => "TAB",
        '\0' => "NUL",
        '\u{1b}' => "ESC",
        '\u{7f}' => "DEL",
        '\u{a0}' => "NBSP",
        '\u{ad}' => "SHY",
        '\u{200b}' => "ZWSP",
        '\u{200c}' => "ZWNJ",
        '\u{200d}' => "ZWJ",
        '\u{200e}' => "LRM",
        '\u{200f}' => "RLM",
        '\u{202a}' => "LRE",
        '\u{202b}' => "RLE",
        '\u{202c}' => "PDF",
        '\u{202d}' => "LRO",
        '\u{202e}' => "RLO",
        '\u{2066}' => "LRI",
        '\u{2067}' => "RLI",
        '\u{2068}' => "FSI",
        '\u{2069}' => "PDI",
        '\u{2028}' => "LSEP",
        '\u{2029}' => "PSEP",
        '\u{feff}' => "BOM",
        _ => return None,
    })
}

/// Characters that draw nothing, or change how their neighbours are drawn.
fn invisible(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{a0}' | '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{1680}'
                | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}'
                | '\u{2000}'..='\u{200f}' | '\u{2028}'..='\u{202f}' | '\u{205f}'..='\u{206f}'
                | '\u{2800}' | '\u{3000}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
                | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}' | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0000}'..='\u{e0fff}'
        )
}

fn push_mark(out: &mut String, c: char) {
    out.push('⟦');
    match mark(c) {
        Some(name) => out.push_str(name),
        None => out.push_str(&format!("U+{:04X}", c as u32)),
    }
    out.push('⟧');
}

/// For a command, a path or a reason: every invisible character is marked
/// and counts as suspicious. A line break keeps breaking the line after its mark.
pub fn reveal(text: &str) -> Revealed {
    let mut out = String::with_capacity(text.len());
    let mut hidden = false;
    for c in text.chars() {
        // The brackets themselves are escaped so that a mark cannot be forged.
        if c == '⟦' || c == '⟧' {
            hidden = true;
            out.push_str(&format!("⟦U+{:04X}⟧", c as u32));
        } else if invisible(c) {
            hidden = true;
            push_mark(&mut out, c);
            if c == '\n' {
                out.push('\n');
            }
        } else {
            out.push(c);
        }
    }
    Revealed { text: out, hidden }
}

/// For file contents: line breaks and tabs are ordinary there, so they stay
/// as they are and do not count as suspicious.
pub fn reveal_content(text: &str) -> Revealed {
    let mut out = String::with_capacity(text.len());
    let mut hidden = false;
    for c in text.chars() {
        if c == '\n' || c == '\t' {
            out.push(c);
        } else if c == '⟦' || c == '⟧' {
            hidden = true;
            out.push_str(&format!("⟦U+{:04X}⟧", c as u32));
        } else if invisible(c) {
            hidden = true;
            push_mark(&mut out, c);
        } else {
            out.push(c);
        }
    }
    Revealed { text: out, hidden }
}

/// A text of [`reveal`] on one line and without its marks, for a place where a
/// mark would only be noise. A mark cannot be forged, so nothing else goes.
pub fn without_marks(revealed: &str) -> String {
    let mut out = String::with_capacity(revealed.len());
    let mut rest = revealed;
    while let Some((before, mark)) = rest.split_once('⟦') {
        out.push_str(before);
        out.push(' ');
        // A shortened text may end in the middle of a mark.
        rest = mark.split_once('⟧').map_or("", |(_, after)| after);
    }
    out.push_str(rest);
    let words: Vec<&str> = out.split_whitespace().collect();
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_untouched() {
        for text in ["ls -la /var/log", "cat «файл».txt", "echo 'a b'  c"] {
            let shown = reveal(text);
            assert_eq!(shown.text, text);
            assert!(!shown.hidden);
        }
    }

    #[test]
    fn hidden_characters_are_named() {
        let shown = reveal("ls\nrm -rf /");
        assert_eq!(shown.text, "ls⟦LF⟧\nrm -rf /");
        assert!(shown.hidden);

        let shown = reveal("a\u{202e}b\u{200b}c\u{feff}\td\r\u{1b}[0m\0");
        assert_eq!(shown.text, "a⟦RLO⟧b⟦ZWSP⟧c⟦BOM⟧⟦TAB⟧d⟦CR⟧⟦ESC⟧[0m⟦NUL⟧");
        assert!(shown.hidden);

        // No name in the table: the code point is shown.
        assert_eq!(reveal("a\u{e0041}b\u{3000}").text, "a⟦U+E0041⟧b⟦U+3000⟧");
    }

    #[test]
    fn a_mark_cannot_be_forged() {
        let shown = reveal("echo ⟦LF⟧");
        assert_eq!(shown.text, "echo ⟦U+27E6⟧LF⟦U+27E7⟧");
        assert!(shown.hidden);
    }

    #[test]
    fn marks_can_be_left_out() {
        let shown = reveal("Claude\n\u{202e}Code\t\u{1b}[1m ⟦LF⟧\u{200b}");
        assert_eq!(without_marks(&shown.text), "Claude Code [1m LF");
        assert_eq!(without_marks("Codex⟦RL…"), "Codex");
        assert_eq!(without_marks("⟦LF⟧\n"), "");
    }

    #[test]
    fn file_contents_keep_lines_and_tabs() {
        let shown = reveal_content("a\n\tb\n");
        assert_eq!(shown.text, "a\n\tb\n");
        assert!(!shown.hidden);
        let shown = reveal_content("a\r\nb\u{200d}");
        assert_eq!(shown.text, "a⟦CR⟧\nb⟦ZWJ⟧");
        assert!(shown.hidden);
    }
}
