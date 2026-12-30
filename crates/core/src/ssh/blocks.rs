//! A shell that tells where each command begins and ends, for the blocks in
//! the terminal. Nothing is written on the server: bash gets the marks
//! (OSC 133, as in other terminals) through its environment.

/// Run by bash once, before the first prompt and after the person's own files.
/// It must hold no single quotes, newlines, `!` or doubled backslashes: the
/// login shell that reads the command may be fish or csh.
const INIT: &str = concat!(
    // What is left in PROMPT_COMMAND does nothing from now on, and programs
    // started from here do not inherit it.
    "BOXFISH_INIT=:; export -n BOXFISH_INIT PROMPT_COMMAND; ",
    "__boxfish_prompt() { local s=$?; ",
    r#"case "$PS1" in *"133;A"*) ;; *) PS1="\[\e]133;D;\$?\a\e]133;A\a\]$PS1\[\e]133;B\a\]";; esac; "#,
    r#"case "$PS2" in *"133;P"*) ;; *) PS2="\[\e]133;P\a\]$PS2\[\e]133;B\a\]";; esac; "#,
    // The folder, to come back to it when the connection is lost.
    r#"case "$PWD" in *[[:cntrl:]]*) ;; *) printf "\033]133;W;%s\007" "$PWD";; esac; "#,
    "__boxfish_at=1; return $s; }; ",
    // Bash before 4.4 has no PS0.
    r#"__boxfish_run() { case "$__boxfish_at$BASH_COMMAND" in 1__boxfish*) ;; "#,
    r#"1*) __boxfish_at=; printf "\033]133;C\007";; esac; }; "#,
    r#"if ((BASH_VERSINFO[0]*100+BASH_VERSINFO[1]>=404)); then PS0="\e]133;C\a$PS0"; "#,
    r#"elif [ -z "$(trap -p DEBUG)" ]; then trap __boxfish_run DEBUG; fi; "#,
    // Last, so that whatever sets PS1 anew has done it.
    r#"case "$(declare -p PROMPT_COMMAND)" in "declare -a"*) PROMPT_COMMAND+=(__boxfish_prompt);; "#,
    r#"*) printf -v PROMPT_COMMAND "%s\n%s" "$PROMPT_COMMAND" __boxfish_prompt;; esac; "#,
    "__boxfish_prompt",
);

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Any program can print the mark of a folder, and the login shell may be fish
/// or csh, so a path with anything special to them is not taken.
fn may_enter(folder: &str) -> bool {
    let special = |c: char| c.is_control() || ['\'', '\\', '!'].contains(&c);
    folder.starts_with('/') && !folder.contains(special)
}

/// Starts the login shell of the person as the server would, with the marks if
/// it is bash. The server greets only those who ask for no command, so the
/// message of the day is shown here. The shell starts in `folder` when it is
/// still there.
pub(crate) fn command(folder: Option<&str>) -> String {
    let folder = folder.filter(|folder| may_enter(folder));
    let folder = folder.map(|folder| format!("cd {} 2>/dev/null; ", quoted(folder)));
    let script = format!(
        r#"{}[ -e "$HOME/.hushlogin" ] || cat /run/motd.dynamic /etc/motd 2>/dev/null; case "$SHELL" in */bash) BOXFISH_INIT={}; PROMPT_COMMAND={}; export BOXFISH_INIT PROMPT_COMMAND;; esac; exec "${{SHELL:-/bin/sh}}" -l"#,
        folder.unwrap_or_default(),
        quoted(INIT),
        quoted(r#"eval "$BOXFISH_INIT""#),
    );
    format!("exec /bin/sh -c {}", quoted(&script))
}

#[cfg(test)]
mod tests {
    use super::{INIT, command};

    #[test]
    fn the_command_survives_any_login_shell() {
        assert!(!INIT.contains(['\'', '\n', '!']) && !INIT.contains(r"\\"));
        let command = command(std::env::var("BOXFISH_PRINT_FOLDER").ok().as_deref());
        assert!(!command.contains(['\n', '!']) && !command.contains(r"\\'"));
        if let Some(path) = std::env::var_os("BOXFISH_PRINT_BLOCKS") {
            std::fs::write(path, &command).unwrap();
        }
    }

    #[test]
    fn only_a_plain_folder_is_entered() {
        assert!(command(Some("/srv/мой магазин")).contains("cd '\\''/srv/мой магазин'\\'' 2>"));
        for bad in ["srv", "", "/a'b", "/a\\b", "/a!b", "/a\nb", "/a\u{1b}b"] {
            assert_eq!(command(Some(bad)), command(None), "{bad:?}");
        }
    }
}
