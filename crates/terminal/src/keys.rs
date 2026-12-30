//! Keystroke to byte-sequence encoding (xterm conventions).

use alacritty_terminal::term::TermMode;
use gpui_kit::{Keystroke, Modifiers};

/// Maps a key of a Cyrillic layout to the Latin key at the same position, so that
/// Ctrl+С (Cyrillic) acts as Ctrl+C. Other keys are returned lowercased.
pub fn latin_key(key: &str) -> String {
    const CYR: &str = not_text!("йцукенгшщзхъфывапролджэячсмитьбюёіїєў");
    const LAT: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.`s]'o";
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        let lower = c.to_lowercase().next().unwrap_or(c);
        if let Some(pos) = CYR.chars().position(|x| x == lower) {
            return LAT.chars().nth(pos).unwrap_or(lower).to_string();
        }
        return lower.to_string();
    }
    key.to_lowercase()
}

/// xterm modifier parameter: 1 + shift(1) + alt(2) + ctrl(4).
fn modifier_param(m: &Modifiers) -> u8 {
    1 + m.shift as u8 + 2 * m.alt as u8 + 4 * m.control as u8
}

/// Control byte for Ctrl+`key`, where `key` is the unshifted Latin key.
fn control_byte(key: &str) -> Option<u8> {
    let mut chars = key.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    Some(match c {
        'a'..='z' => c as u8 - b'a' + 1,
        '@' | '2' | '`' | '~' => 0x00,
        '[' | '3' | '{' => 0x1b,
        '\\' | '4' | '|' => 0x1c,
        ']' | '5' | '}' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '7' | '/' | '-' | '?' => 0x1f,
        '8' => 0x7f,
        _ => return None,
    })
}

/// Encodes a key press. Returns `None` for keys that produce text (it arrives through
/// the text-input path, which also serves IME) and for keys left to the application,
/// such as Ctrl+Shift+letter (on macOS, those with Cmd).
pub fn encode_key(keystroke: &Keystroke, mode: TermMode) -> Option<Vec<u8>> {
    let m = &keystroke.modifiers;
    if m.platform {
        return None;
    }
    let key = latin_key(&keystroke.key);
    let modified = m.shift || m.alt || m.control;
    let param = modifier_param(m);
    let app_cursor = mode.contains(TermMode::APP_CURSOR);

    // CSI/SS3 keys that end in a letter.
    let letter = match key.as_str() {
        "up" => Some('A'),
        "down" => Some('B'),
        "right" => Some('C'),
        "left" => Some('D'),
        "home" => Some('H'),
        "end" => Some('F'),
        "f1" => Some('P'),
        "f2" => Some('Q'),
        "f3" => Some('R'),
        "f4" => Some('S'),
        _ => None,
    };
    if let Some(letter) = letter {
        let function_key = key.starts_with('f');
        return Some(if modified {
            format!("\x1b[1;{param}{letter}").into_bytes()
        } else if function_key || app_cursor {
            format!("\x1bO{letter}").into_bytes()
        } else {
            format!("\x1b[{letter}").into_bytes()
        });
    }

    // CSI keys that end in a tilde.
    let tilde = match key.as_str() {
        "insert" => Some(2),
        "delete" => Some(3),
        "pageup" => Some(5),
        "pagedown" => Some(6),
        "f5" => Some(15),
        "f6" => Some(17),
        "f7" => Some(18),
        "f8" => Some(19),
        "f9" => Some(20),
        "f10" => Some(21),
        "f11" => Some(23),
        "f12" => Some(24),
        "f13" => Some(25),
        "f14" => Some(26),
        "f15" => Some(28),
        "f16" => Some(29),
        "f17" => Some(31),
        "f18" => Some(32),
        "f19" => Some(33),
        "f20" => Some(34),
        _ => None,
    };
    if let Some(code) = tilde {
        return Some(if modified {
            format!("\x1b[{code};{param}~").into_bytes()
        } else {
            format!("\x1b[{code}~").into_bytes()
        });
    }

    let with_alt = |mut bytes: Vec<u8>| {
        if m.alt {
            bytes.insert(0, 0x1b);
        }
        bytes
    };

    match key.as_str() {
        "enter" => {
            let bytes = if m.shift && !m.control {
                vec![b'\n']
            } else if mode.contains(TermMode::LINE_FEED_NEW_LINE) {
                vec![b'\r', b'\n']
            } else {
                vec![b'\r']
            };
            return Some(with_alt(bytes));
        }
        "tab" => {
            if m.control {
                // No standard encoding; left to the application (tab switching).
                return None;
            }
            return Some(with_alt(if m.shift {
                b"\x1b[Z".to_vec()
            } else {
                vec![b'\t']
            }));
        }
        "backspace" => {
            return Some(with_alt(vec![if m.control { 0x08 } else { 0x7f }]));
        }
        "escape" => return Some(with_alt(vec![0x1b])),
        "space" => {
            if m.control {
                return Some(with_alt(vec![0x00]));
            }
            if m.alt {
                return Some(vec![0x1b, b' ']);
            }
            return None;
        }
        _ => {}
    }

    if m.control {
        // Ctrl+Shift+letter belongs to the application (copy, paste, its own shortcuts).
        // On macOS those are on Cmd, and every Ctrl goes to the program.
        if !cfg!(target_os = "macos")
            && m.shift
            && key.len() == 1
            && key.as_bytes()[0].is_ascii_lowercase()
        {
            return None;
        }
        return control_byte(&key).map(|b| with_alt(vec![b]));
    }

    if m.alt {
        let mut chars = key.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            let c = if m.shift { c.to_ascii_uppercase() } else { c };
            let mut bytes = vec![0x1b];
            bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            return Some(bytes);
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(source: &'static str) -> Keystroke {
        Keystroke::parse(source).unwrap()
    }

    fn enc(source: &'static str) -> Option<String> {
        encode_key(&key(source), TermMode::empty()).map(|b| String::from_utf8(b).unwrap())
    }

    fn enc_mode(source: &'static str, mode: TermMode) -> Option<String> {
        encode_key(&key(source), mode).map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn plain_text_goes_through_text_input() {
        assert_eq!(enc("a"), None);
        assert_eq!(enc("shift-a"), None);
        assert_eq!(enc("space"), None);
        assert_eq!(enc("1"), None);
    }

    #[test]
    fn arrows_and_application_cursor() {
        assert_eq!(enc("up").as_deref(), Some("\x1b[A"));
        assert_eq!(enc("left").as_deref(), Some("\x1b[D"));
        assert_eq!(
            enc_mode("up", TermMode::APP_CURSOR).as_deref(),
            Some("\x1bOA")
        );
        assert_eq!(
            enc_mode("home", TermMode::APP_CURSOR).as_deref(),
            Some("\x1bOH")
        );
        assert_eq!(enc("home").as_deref(), Some("\x1b[H"));
        assert_eq!(enc("end").as_deref(), Some("\x1b[F"));
        // Modifiers always use the CSI form, even in application mode.
        assert_eq!(enc("ctrl-right").as_deref(), Some("\x1b[1;5C"));
        assert_eq!(enc("shift-left").as_deref(), Some("\x1b[1;2D"));
        assert_eq!(enc("alt-up").as_deref(), Some("\x1b[1;3A"));
        assert_eq!(enc("ctrl-shift-up").as_deref(), Some("\x1b[1;6A"));
        assert_eq!(
            enc_mode("ctrl-alt-shift-down", TermMode::APP_CURSOR).as_deref(),
            Some("\x1b[1;8B")
        );
    }

    #[test]
    fn function_and_editing_keys() {
        assert_eq!(enc("f1").as_deref(), Some("\x1bOP"));
        assert_eq!(enc("f4").as_deref(), Some("\x1bOS"));
        assert_eq!(enc("shift-f1").as_deref(), Some("\x1b[1;2P"));
        assert_eq!(enc("f5").as_deref(), Some("\x1b[15~"));
        assert_eq!(enc("f12").as_deref(), Some("\x1b[24~"));
        assert_eq!(enc("ctrl-f5").as_deref(), Some("\x1b[15;5~"));
        assert_eq!(enc("alt-f12").as_deref(), Some("\x1b[24;3~"));
        assert_eq!(enc("delete").as_deref(), Some("\x1b[3~"));
        assert_eq!(enc("ctrl-delete").as_deref(), Some("\x1b[3;5~"));
        assert_eq!(enc("pageup").as_deref(), Some("\x1b[5~"));
        assert_eq!(enc("pagedown").as_deref(), Some("\x1b[6~"));
        assert_eq!(enc("insert").as_deref(), Some("\x1b[2~"));
    }

    #[test]
    fn simple_keys() {
        assert_eq!(enc("enter").as_deref(), Some("\r"));
        assert_eq!(enc("alt-enter").as_deref(), Some("\x1b\r"));
        assert_eq!(enc("shift-enter").as_deref(), Some("\n"));
        assert_eq!(
            enc_mode("enter", TermMode::LINE_FEED_NEW_LINE).as_deref(),
            Some("\r\n")
        );
        assert_eq!(enc("tab").as_deref(), Some("\t"));
        assert_eq!(enc("shift-tab").as_deref(), Some("\x1b[Z"));
        assert_eq!(enc("ctrl-tab"), None);
        assert_eq!(enc("backspace").as_deref(), Some("\x7f"));
        assert_eq!(enc("ctrl-backspace").as_deref(), Some("\x08"));
        assert_eq!(enc("alt-backspace").as_deref(), Some("\x1b\x7f"));
        assert_eq!(enc("escape").as_deref(), Some("\x1b"));
        assert_eq!(enc("ctrl-space").as_deref(), Some("\0"));
    }

    #[test]
    fn control_combinations() {
        assert_eq!(enc("ctrl-c").as_deref(), Some("\x03"));
        assert_eq!(enc("ctrl-a").as_deref(), Some("\x01"));
        assert_eq!(enc("ctrl-z").as_deref(), Some("\x1a"));
        assert_eq!(enc("ctrl-[").as_deref(), Some("\x1b"));
        assert_eq!(enc("ctrl-\\").as_deref(), Some("\x1c"));
        assert_eq!(enc("ctrl-]").as_deref(), Some("\x1d"));
        assert_eq!(enc("ctrl-/").as_deref(), Some("\x1f"));
        assert_eq!(enc("ctrl-alt-c").as_deref(), Some("\x1b\x03"));
        // Reserved for the application.
        // On macOS the shortcuts of the application are on Cmd.
        let shifted = |byte| cfg!(target_os = "macos").then_some(byte);
        assert_eq!(enc("ctrl-shift-c").as_deref(), shifted("\x03"));
        assert_eq!(enc("ctrl-shift-t").as_deref(), shifted("\x14"));
        assert_eq!(enc("ctrl-="), None);
        assert_eq!(enc("cmd-c"), None);
    }

    #[test]
    fn control_with_russian_layout() {
        // Windows reports the layout's own letter as the key.
        let cyr = |key: &str, shift: bool| Keystroke {
            modifiers: Modifiers {
                control: true,
                shift,
                ..Default::default()
            },
            key: key.to_string(),
            key_char: None,
        };
        let enc = |k: Keystroke| encode_key(&k, TermMode::empty());
        assert_eq!(enc(cyr("с", false)), Some(vec![0x03])); // Ctrl+С = Ctrl+C
        assert_eq!(enc(cyr("С", false)), Some(vec![0x03])); // uppercase as reported
        assert_eq!(enc(cyr("в", false)), Some(vec![0x04])); // Ctrl+D
        assert_eq!(enc(cyr("я", false)), Some(vec![0x1a])); // Ctrl+Z
        assert_eq!(enc(cyr("д", false)), Some(vec![0x0c])); // Ctrl+L
        assert_eq!(enc(cyr("х", false)), Some(vec![0x1b])); // Ctrl+[
        // Ctrl+Shift+С stays with the app, but not on macOS.
        let shifted = cfg!(target_os = "macos").then(|| vec![0x03]);
        assert_eq!(enc(cyr("с", true)), shifted);
        assert_eq!(latin_key("Ф"), "a");
        assert_eq!(latin_key("і"), "s");
        assert_eq!(latin_key("PageUp"), "pageup");
    }

    #[test]
    fn alt_combinations() {
        assert_eq!(enc("alt-b").as_deref(), Some("\x1bb"));
        assert_eq!(enc("alt-shift-b").as_deref(), Some("\x1bB"));
        assert_eq!(enc("alt-.").as_deref(), Some("\x1b."));
        assert_eq!(enc("alt-space").as_deref(), Some("\x1b "));
        let cyr = Keystroke {
            modifiers: Modifiers {
                alt: true,
                ..Default::default()
            },
            key: "и".to_string(),
            key_char: None,
        };
        assert_eq!(encode_key(&cyr, TermMode::empty()), Some(b"\x1bb".to_vec()));
    }
}
