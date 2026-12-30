//! Mouse reporting to the program (SGR, UTF-8 and legacy X10 encodings) and paste preparation.

use alacritty_terminal::term::TermMode;
use gpui_kit::Modifiers;

/// What the mouse did, in terms the protocol understands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press(u8),
    Release(u8),
    /// Motion with the given button held, or `None` for plain hovering.
    Motion(Option<u8>),
    WheelUp,
    WheelDown,
}

/// Protocol button numbers.
pub const BUTTON_LEFT: u8 = 0;
pub const BUTTON_MIDDLE: u8 = 1;
pub const BUTTON_RIGHT: u8 = 2;

/// Encodes a mouse event at zero-based viewport cell (`col`, `row`).
/// Returns `None` when the program did not ask for this kind of event.
pub fn mouse_report(
    action: MouseAction,
    col: usize,
    row: usize,
    modifiers: &Modifiers,
    mode: TermMode,
) -> Option<Vec<u8>> {
    if !mode.intersects(TermMode::MOUSE_MODE) {
        return None;
    }
    let (mut code, release) = match action {
        MouseAction::Press(b) => (b, false),
        MouseAction::Release(b) => (b, true),
        MouseAction::Motion(button) => {
            let wanted = match button {
                Some(_) => mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION),
                None => mode.contains(TermMode::MOUSE_MOTION),
            };
            if !wanted {
                return None;
            }
            (button.unwrap_or(3) + 32, false)
        }
        MouseAction::WheelUp => (64, false),
        MouseAction::WheelDown => (65, false),
    };
    code += 4 * modifiers.shift as u8 + 8 * modifiers.alt as u8 + 16 * modifiers.control as u8;

    if mode.contains(TermMode::SGR_MOUSE) {
        let end = if release { 'm' } else { 'M' };
        return Some(format!("\x1b[<{code};{};{}{end}", col + 1, row + 1).into_bytes());
    }

    // Legacy encoding has no release button: it reports button 3.
    if release {
        code = (code & !3) | 3;
    }
    let mut out = vec![0x1b, b'[', b'M', 32 + code];
    let utf8 = mode.contains(TermMode::UTF8_MOUSE);
    for pos in [col, row] {
        let value = 32 + 1 + pos as u32;
        if utf8 && value >= 0x80 {
            if value > 0x7ff {
                return None;
            }
            out.push(0xc0 | (value >> 6) as u8);
            out.push(0x80 | (value & 0x3f) as u8);
        } else if value > 0xff {
            return None;
        } else {
            out.push(value as u8);
        }
    }
    Some(out)
}

/// Bytes for a wheel step when the program takes no mouse events but runs on the
/// alternate screen (less, man, vim): the wheel becomes arrow keys.
pub fn alt_scroll_bytes(up: bool, lines: usize, mode: TermMode) -> Option<Vec<u8>> {
    if mode.intersects(TermMode::MOUSE_MODE)
        || !mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
    {
        return None;
    }
    let intro = if mode.contains(TermMode::APP_CURSOR) {
        b'O'
    } else {
        b'['
    };
    let step = [0x1b, intro, if up { b'A' } else { b'B' }];
    Some(step.repeat(lines))
}

/// What to do with pasted text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Paste {
    /// Send these bytes.
    Send(Vec<u8>),
    /// Several lines and the program does not handle bracketed paste: each line would
    /// run as a command, so the user must confirm first.
    Confirm { text: String, lines: usize },
}

/// Prepares clipboard text for the program.
pub fn prepare_paste(text: &str, mode: TermMode) -> Paste {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        return Paste::Send(bracketed_paste_bytes(text));
    }
    let normalized = normalize_newlines(text);
    let body = normalized.trim_end_matches('\r');
    if body.contains('\r') {
        return Paste::Confirm {
            text: text.to_string(),
            lines: body.split('\r').count(),
        };
    }
    Paste::Send(normalized.into_bytes())
}

/// Bytes for a paste the user has confirmed (or that needs no confirmation).
pub fn paste_bytes(text: &str, mode: TermMode) -> Vec<u8> {
    if mode.contains(TermMode::BRACKETED_PASTE) {
        bracketed_paste_bytes(text)
    } else {
        normalize_newlines(text).into_bytes()
    }
}

fn bracketed_paste_bytes(text: &str) -> Vec<u8> {
    // Dropping ESC keeps the text from closing the bracket early; ^C would abort the paste.
    let clean: String = text
        .chars()
        .filter(|c| !matches!(c, '\x1b' | '\x03'))
        .collect();
    format!("\x1b[200~{clean}\x1b[201~").into_bytes()
}

/// Terminals send Enter as CR, whatever the clipboard used.
fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\r").replace('\n', "\r")
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers {
        control: false,
        alt: false,
        shift: false,
        platform: false,
        function: false,
    };

    fn sgr() -> TermMode {
        TermMode::MOUSE_REPORT_CLICK | TermMode::SGR_MOUSE
    }

    fn text(bytes: Option<Vec<u8>>) -> Option<String> {
        bytes.map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn nothing_without_mouse_mode() {
        let r = mouse_report(
            MouseAction::Press(BUTTON_LEFT),
            0,
            0,
            &NONE,
            TermMode::SGR_MOUSE,
        );
        assert_eq!(r, None);
    }

    #[test]
    fn sgr_press_release_and_wheel() {
        let r = |a| text(mouse_report(a, 9, 4, &NONE, sgr()));
        assert_eq!(
            r(MouseAction::Press(BUTTON_LEFT)).as_deref(),
            Some("\x1b[<0;10;5M")
        );
        assert_eq!(
            r(MouseAction::Release(BUTTON_LEFT)).as_deref(),
            Some("\x1b[<0;10;5m")
        );
        assert_eq!(
            r(MouseAction::Press(BUTTON_RIGHT)).as_deref(),
            Some("\x1b[<2;10;5M")
        );
        assert_eq!(
            r(MouseAction::Press(BUTTON_MIDDLE)).as_deref(),
            Some("\x1b[<1;10;5M")
        );
        assert_eq!(r(MouseAction::WheelUp).as_deref(), Some("\x1b[<64;10;5M"));
        assert_eq!(r(MouseAction::WheelDown).as_deref(), Some("\x1b[<65;10;5M"));
    }

    #[test]
    fn sgr_modifiers() {
        let mods = Modifiers {
            control: true,
            alt: true,
            ..NONE
        };
        let r = mouse_report(MouseAction::Press(BUTTON_LEFT), 0, 0, &mods, sgr());
        assert_eq!(text(r).as_deref(), Some("\x1b[<24;1;1M"));
    }

    #[test]
    fn motion_needs_the_right_mode() {
        let drag = MouseAction::Motion(Some(BUTTON_LEFT));
        let hover = MouseAction::Motion(None);
        assert_eq!(mouse_report(drag, 1, 1, &NONE, sgr()), None);
        let drag_mode = sgr() | TermMode::MOUSE_DRAG;
        assert_eq!(
            text(mouse_report(drag, 1, 1, &NONE, drag_mode)).as_deref(),
            Some("\x1b[<32;2;2M")
        );
        assert_eq!(mouse_report(hover, 1, 1, &NONE, drag_mode), None);
        let any = sgr() | TermMode::MOUSE_MOTION;
        assert_eq!(
            text(mouse_report(hover, 1, 1, &NONE, any)).as_deref(),
            Some("\x1b[<35;2;2M")
        );
    }

    #[test]
    fn legacy_encoding() {
        let mode = TermMode::MOUSE_REPORT_CLICK;
        let press = mouse_report(MouseAction::Press(BUTTON_LEFT), 0, 0, &NONE, mode);
        assert_eq!(press, Some(vec![0x1b, b'[', b'M', 32, 33, 33]));
        let release = mouse_report(MouseAction::Release(BUTTON_LEFT), 2, 3, &NONE, mode);
        assert_eq!(release, Some(vec![0x1b, b'[', b'M', 35, 35, 36]));
        // Column 300 does not fit one byte.
        assert_eq!(
            mouse_report(MouseAction::Press(0), 300, 0, &NONE, mode),
            None
        );
        let utf8 = mouse_report(
            MouseAction::Press(0),
            300,
            0,
            &NONE,
            mode | TermMode::UTF8_MOUSE,
        );
        assert_eq!(utf8, Some(vec![0x1b, b'[', b'M', 32, 0xc5, 0x8d, 33]));
    }

    #[test]
    fn wheel_becomes_arrows_on_alt_screen() {
        let mode = TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL;
        assert_eq!(
            alt_scroll_bytes(true, 2, mode),
            Some(b"\x1b[A\x1b[A".to_vec())
        );
        assert_eq!(
            alt_scroll_bytes(false, 1, mode | TermMode::APP_CURSOR),
            Some(b"\x1bOB".to_vec())
        );
        assert_eq!(alt_scroll_bytes(true, 1, TermMode::ALTERNATE_SCROLL), None);
        assert_eq!(
            alt_scroll_bytes(true, 1, mode | TermMode::MOUSE_REPORT_CLICK),
            None
        );
    }

    #[test]
    fn bracketed_paste_wraps_and_cleans() {
        let got = prepare_paste("ls\nrm \x1b[201~x\x03", TermMode::BRACKETED_PASTE);
        assert_eq!(
            got,
            Paste::Send(b"\x1b[200~ls\nrm [201~x\x1b[201~".to_vec())
        );
    }

    #[test]
    fn plain_paste_single_line() {
        assert_eq!(
            prepare_paste("echo hi", TermMode::empty()),
            Paste::Send(b"echo hi".to_vec())
        );
        // A trailing newline is still one line.
        assert_eq!(
            prepare_paste("echo hi\r\n", TermMode::empty()),
            Paste::Send(b"echo hi\r".to_vec())
        );
    }

    #[test]
    fn plain_paste_of_several_lines_asks_first() {
        let text = "sudo rm -rf /tmp/x\nreboot\n";
        assert_eq!(
            prepare_paste(text, TermMode::empty()),
            Paste::Confirm {
                text: text.to_string(),
                lines: 2
            }
        );
        assert_eq!(
            paste_bytes(text, TermMode::empty()),
            b"sudo rm -rf /tmp/x\rreboot\r".to_vec()
        );
    }
}
