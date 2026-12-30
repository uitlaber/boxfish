//! What a start of the program asks for: its window, the relay of an agent, or
//! a few words in a terminal.

use std::ffi::OsString;
use std::io::Write as _;

#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    Window,
    /// `boxfish mcp`.
    Relay,
    /// The version, to standard output.
    Version,
    /// The help that was asked for.
    Help,
    /// The help after an argument that is not known, to standard error.
    Unknown,
}

/// `args` without the name of the program.
pub fn read(args: impl IntoIterator<Item = OsString>) -> Start {
    let mut args = args
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .peekable();
    if args.peek().is_some_and(|arg| arg == "mcp") {
        return Start::Relay;
    }
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => return Start::Help,
            "--version" => return Start::Version,
            // Older macOS names the process to a program it starts.
            _ if cfg!(target_os = "macos") && arg.starts_with("-psn_") => {}
            // A setting of macOS for this one start, with its value.
            _ if cfg!(target_os = "macos")
                && (arg.starts_with("-NS") || arg.starts_with("-Apple")) =>
            {
                args.next();
            }
            _ => return Start::Unknown,
        }
    }
    Start::Window
}

/// The help, with the line that connects Claude Code.
fn help() -> String {
    let exe = std::env::current_exe().unwrap_or_else(|_| "boxfish".into());
    format!(
        "Boxfish {version}: an SSH client.\n\
         \n\
         boxfish              open the window\n\
         boxfish mcp          relay between an AI agent and the running window\n\
         boxfish --version    print the version\n\
         boxfish -h, --help   print this help\n\
         \n\
         Connect Claude Code:\n  {claude}",
        version = env!("CARGO_PKG_VERSION"),
        claude = boxfish_mcp::setup_lines(&exe).claude,
    )
}

/// Answers a start that opens no window.
pub fn answer(start: &Start) -> std::process::ExitCode {
    match start {
        Start::Version => say(&format!("Boxfish {}", env!("CARGO_PKG_VERSION")), false),
        Start::Help => say(&help(), false),
        _ => {
            say(&help(), true);
            return std::process::ExitCode::from(2);
        }
    }
    std::process::ExitCode::SUCCESS
}

/// Writes to the stream the caller gave. The release build for Windows is not
/// a console program: started from a terminal without a pipe it has no
/// streams, and writes into that terminal's console.
fn say(text: &str, error: bool) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Console::{
            ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE,
        };
        let which = if error {
            STD_ERROR_HANDLE
        } else {
            STD_OUTPUT_HANDLE
        };
        // SAFETY: calls that only read and set the handles of this process.
        let handle = unsafe { GetStdHandle(which) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            // SAFETY: as above.
            if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } != 0
                && let Ok(mut console) = std::fs::OpenOptions::new().write(true).open("CONOUT$")
            {
                // The prompt of the terminal is already on this line.
                let _ = write!(console, "\r\n{}\r\n", text.replace('\n', "\r\n"));
            }
            return;
        }
    }
    // A closed pipe is not worth a panic.
    let _ = match error {
        true => writeln!(std::io::stderr(), "{text}"),
        false => writeln!(std::io::stdout(), "{text}"),
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(args: &[&str]) -> Start {
        read(args.iter().map(OsString::from))
    }

    #[test]
    fn only_a_start_without_arguments_opens_the_window() {
        assert_eq!(start(&[]), Start::Window);
        assert_eq!(start(&["mcp"]), Start::Relay);
        assert_eq!(start(&["mcp", "--anything"]), Start::Relay);
        assert_eq!(start(&["--help"]), Start::Help);
        assert_eq!(start(&["-h"]), Start::Help);
        assert_eq!(start(&["--version"]), Start::Version);
        for wrong in [
            &["--hlep"][..],
            &["-v"],
            &["host.example"],
            &[""],
            &["--", "mcp"],
        ] {
            assert_eq!(start(wrong), Start::Unknown, "{wrong:?}");
        }
    }

    #[test]
    fn what_the_system_itself_passes_is_let_through_on_a_mac() {
        let mac = match cfg!(target_os = "macos") {
            true => Start::Window,
            false => Start::Unknown,
        };
        assert_eq!(start(&["-psn_0_12345"]), mac);
        assert_eq!(start(&["-AppleLanguages", "(ru)"]), mac);
        assert_eq!(start(&["-NSDocumentRevisionsDebugMode", "YES"]), mac);
    }

    #[test]
    fn the_help_is_english_and_gives_the_line_for_claude() {
        let help = help();
        assert!(!help.chars().any(|c| ('а'..='я').contains(&c)));
        assert!(help.contains("claude mcp add --scope user boxfish -- \""));
        assert!(help.contains("boxfish mcp"));
        assert!(help.lines().count() < 15);
    }
}
