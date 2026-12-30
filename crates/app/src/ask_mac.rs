//! A question for an agent in a new window of Terminal.
//!
//! Terminal opens a script and passes it nothing, so the question lies in a
//! file next to the script. The script never contains the text of a server: it
//! reads the file into a variable, removes both and becomes the agent.

use crate::ask::{Agent, find, own_console};
use boxfish_core::text::io_text;
use std::{
    ffi::OsStr,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read as _, Write as _},
    os::unix::{
        ffi::OsStrExt as _,
        fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _},
    },
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

/// Folders of questions; the agents themselves start in `boxfish-ask`.
const PREFIX: &str = "boxfish-ask-";

/// A window that has not read its question by now is not going to.
const ABANDONED: Duration = Duration::from_secs(10 * 60);

pub fn installed() -> Vec<Agent> {
    // A program opened from Finder does not get the PATH of the shell.
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let usual: Vec<PathBuf> = home
        .filter(|home| home.is_absolute())
        .map(|home| home.join(".local/bin"))
        .into_iter()
        .chain(["/opt/homebrew/bin".into(), "/usr/local/bin".into()])
        .collect();
    [("Claude Code", "claude"), ("Codex", "codex")]
        .into_iter()
        .filter_map(|(name, file)| {
            let program = find(file, std::env::var_os("PATH"), &usual)?;
            Some(Agent { name, program })
        })
        .collect()
}

pub fn launch(agent: &Agent, question: &str) -> Result<(), String> {
    let mut open = Command::new("/usr/bin/open");
    open.args(["-a", "Terminal"]);
    // Terminal gets the environment of Boxfish if it was not running.
    own_console(&mut open);
    start(&std::env::temp_dir(), agent, question, open)
}

/// Writes the question and its script into `temp` and hands the script to
/// `open`. Nothing is left there if that fails.
fn start(temp: &Path, agent: &Agent, question: &str, mut open: Command) -> Result<(), String> {
    let failed = |error: io::Error| {
        let name = agent.name;
        t!("Не удалось открыть {}: {}", name, io_text(&error))
    };
    let dir = new_folder(temp, PREFIX).map_err(failed)?;
    let started = write(temp, &dir, &agent.program, question)
        .and_then(|script| open.arg(script).output())
        .map_err(failed)
        .and_then(|done| match done.status.success() {
            true => Ok(()),
            false => Err(t!(
                "Не удалось открыть {}: Терминал не запустился",
                agent.name
            )),
        });
    if started.is_err() {
        let _ = fs::remove_dir_all(&dir);
    }
    started
}

fn write(temp: &Path, dir: &Path, program: &Path, question: &str) -> io::Result<PathBuf> {
    let owner = fs::symlink_metadata(dir)?.uid();
    clean(temp, owner);
    let folder = empty_folder(temp, owner)?;
    create(&dir.join("question"), 0o600, question.as_bytes())?;
    let path = dir.join("open.command");
    create(&path, 0o700, &script(dir, &folder, program))?;
    Ok(path)
}

/// A folder nobody else can look into. Its name cannot be guessed, and one that
/// is already there, a link included, is never taken.
fn new_folder(temp: &Path, prefix: &str) -> io::Result<PathBuf> {
    let mut random = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    let dir = temp.join(format!("{prefix}{:032x}", u128::from_ne_bytes(random)));
    DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

fn create(path: &Path, mode: u32, content: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    let mut file = options.write(true).create_new(true).mode(mode).open(path)?;
    file.write_all(content)
}

/// Where the agent starts: it has no project around it to read. The place is
/// the same every time, or the agent would ask each time whether to trust it.
fn empty_folder(temp: &Path, owner: u32) -> io::Result<PathBuf> {
    let usual = temp.join("boxfish-ask");
    let _ = DirBuilder::new().mode(0o700).create(&usual);
    let ours = fs::symlink_metadata(&usual)
        .is_ok_and(|it| it.is_dir() && it.uid() == owner && it.mode() & 0o022 == 0);
    if ours && fs::read_dir(&usual)?.next().is_none() {
        return Ok(usual);
    }
    // Something was left there, or somebody else made it.
    new_folder(temp, "boxfish-agent-")
}

/// Removes the questions whose windows never opened.
fn clean(temp: &Path, owner: u32) {
    for entry in fs::read_dir(temp).into_iter().flatten().flatten() {
        let old = entry.metadata().is_ok_and(|it| {
            let age = it.modified().ok().and_then(|at| at.elapsed().ok());
            it.is_dir() && it.uid() == owner && age.is_some_and(|age| age > ABANDONED)
        });
        if old && entry.file_name().as_bytes().starts_with(PREFIX.as_bytes()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn script(dir: &Path, folder: &Path, program: &Path) -> Vec<u8> {
    // The dot keeps the line breaks at the end, which `$(...)` drops. The usual
    // folders are for `node`, which Codex needs, if the shell does not know them.
    let parts: [&[u8]; 7] = [
        b"#!/bin/sh\ndir=",
        &quoted(dir.as_os_str()),
        b"\nboxfish_question=$(/bin/cat \"$dir/question\" && echo .) || exit 1\n\
          /bin/rm -rf \"$dir\"\n\
          unset CLAUDECODE CLAUDE_CODE_ENTRYPOINT\n\
          PATH=\"$PATH:/opt/homebrew/bin:/usr/local/bin\"\n\
          cd ",
        &quoted(folder.as_os_str()),
        b" || exit 1\nexec ",
        &quoted(program.as_os_str()),
        b" \"${boxfish_question%.}\"\n",
    ];
    parts.concat()
}

/// One word for a shell, whatever is in it.
fn quoted(word: &OsStr) -> Vec<u8> {
    let mut quoted = vec![b'\''];
    for &byte in word.as_bytes() {
        match byte {
            b'\'' => quoted.extend(b"'\\''"),
            byte => quoted.push(byte),
        }
    }
    quoted.push(b'\'');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::Permissions, os::unix::fs::PermissionsExt as _, time::SystemTime};

    /// A folder for the files and an agent that writes down what it got. Both
    /// have names a shell would trip over.
    fn place() -> (tempfile::TempDir, PathBuf, Agent) {
        let root = tempfile::tempdir().unwrap();
        let temp = root.path().join("te mp'$HOME\"`id`");
        fs::create_dir(&temp).unwrap();
        let program = root.path().join("an agent'$(id)\"");
        let out = root.path().display();
        let text = format!(
            "#!/bin/sh\nprintf %s \"$1\" > '{out}/got'\necho $# > '{out}/count'\npwd > '{out}/pwd'\n\
             ls -A > '{out}/files'\nls -A .. > '{out}/around'\nenv > '{out}/env'\n"
        );
        fs::write(&program, text).unwrap();
        fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
        let name = "Codex";
        (root, temp, Agent { name, program })
    }

    /// Instead of Terminal: runs the script it is given.
    fn shell() -> Command {
        let mut command = Command::new("/bin/sh");
        command
            .env("CLAUDECODE", "1")
            .env("CLAUDE_CODE_ENTRYPOINT", "cli");
        command
    }

    fn questions(temp: &Path) -> Vec<PathBuf> {
        let entries = fs::read_dir(temp).unwrap().map(|entry| entry.unwrap());
        entries
            .filter(|entry| entry.file_name().to_str().unwrap().starts_with(PREFIX))
            .map(|entry| entry.path())
            .collect()
    }

    #[test]
    fn a_question_reaches_the_agent_as_it_is_and_leaves_no_files() {
        let (root, temp, agent) = place();
        let mark = root.path().join("ran");
        let touch = format!("touch '{}'", mark.display());
        let hostile = format!(
            "'\"\\ $HOME ${{HOME}} $({touch}) `{touch}`\n'; {touch}; '\n\"; {touch}; \"\n\
             EOF\n%s \\n \\0 * ~ ! # & | < >\tпривет, мир 🐡\n\n\n"
        );
        // As long as the text of a terminal can be.
        let long = "ы'$`".repeat(3_000);
        for question in [hostile.as_str(), &long, "-", "\n", "..", ""] {
            start(&temp, &agent, question, shell()).unwrap();
            let got = fs::read(root.path().join("got")).unwrap();
            assert_eq!(got, question.as_bytes());
            assert!(!mark.exists());
            assert!(questions(&temp).is_empty());
        }
        let read = |name: &str| fs::read_to_string(root.path().join(name)).unwrap();
        assert_eq!(read("count"), "1\n");
        // Everything is gone before the agent starts, not after.
        assert_eq!(read("around"), "boxfish-ask\n");
        assert_eq!(read("files"), "");
        assert!(read("pwd").ends_with("/boxfish-ask\n"));
        for name in [
            "CLAUDECODE=",
            "CLAUDE_CODE_ENTRYPOINT=",
            "boxfish_question=",
        ] {
            assert!(!read("env").contains(name), "{name}");
        }
    }

    #[test]
    fn only_the_owner_can_read_the_files_and_the_script_has_no_question() {
        let (_root, temp, agent) = place();
        let mut open = Command::new("/usr/bin/true");
        open.env_clear();
        start(&temp, &agent, "секрет", open).unwrap();
        let [dir] = &questions(&temp)[..] else {
            panic!("one question was asked")
        };
        let mode = |path: &Path| fs::metadata(path).unwrap().mode() & 0o777;
        assert_eq!(mode(dir), 0o700);
        assert_eq!(mode(&dir.join("question")), 0o600);
        assert_eq!(mode(&dir.join("open.command")), 0o700);
        assert_eq!(mode(&temp.join("boxfish-ask")), 0o700);
        let script = fs::read_to_string(dir.join("open.command")).unwrap();
        assert!(!script.contains("секрет"));
    }

    #[test]
    fn a_window_that_did_not_open_leaves_nothing() {
        let (_root, temp, agent) = place();
        for program in ["/usr/bin/false", "/no/such/program"] {
            let error = start(&temp, &agent, "a", Command::new(program)).unwrap_err();
            assert!(error.starts_with("Не удалось открыть Codex: "), "{error}");
            assert!(questions(&temp).is_empty());
        }
    }

    #[test]
    fn only_old_questions_are_cleaned_up() {
        let (root, temp, agent) = place();
        let old = SystemTime::now() - ABANDONED - Duration::from_secs(5);
        let make = |name: &str, at: SystemTime| {
            let dir = temp.join(name);
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("question"), "a").unwrap();
            File::open(&dir).unwrap().set_modified(at).unwrap();
            dir
        };
        let abandoned = make("boxfish-ask-1", old);
        let opening = make("boxfish-ask-2", SystemTime::now());
        let foreign = make("other", old);
        let link = temp.join("boxfish-ask-3");
        std::os::unix::fs::symlink(root.path(), &link).unwrap();
        start(&temp, &agent, "a", shell()).unwrap();
        assert!(!abandoned.exists());
        assert!(opening.join("question").exists() && foreign.join("question").exists());
        assert!(link.is_symlink() && root.path().join("got").exists());
    }

    #[test]
    fn the_agent_starts_in_a_folder_that_is_empty_and_ours() {
        let (root, temp, agent) = place();
        let read = |name: &str| fs::read_to_string(root.path().join(name)).unwrap();
        let usual = temp.join("boxfish-ask");
        let refused = |why: &str| {
            start(&temp, &agent, "a", shell()).unwrap();
            assert!(read("pwd").contains("/boxfish-agent-"), "{why}");
            assert_eq!(read("files"), "", "{why}");
        };
        std::os::unix::fs::symlink(root.path(), &usual).unwrap();
        refused("a link");
        fs::remove_file(&usual).unwrap();
        fs::create_dir(&usual).unwrap();
        fs::set_permissions(&usual, Permissions::from_mode(0o777)).unwrap();
        refused("open to everybody");
        fs::set_permissions(&usual, Permissions::from_mode(0o700)).unwrap();
        fs::write(usual.join("CLAUDE.md"), "").unwrap();
        refused("not empty");
    }
}
