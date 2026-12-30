//! Editors installed on this computer, starting one, and the temporary copy
//! it edits.

use crate::paths;
use boxfish_core::{model::new_id, ssh::SshError, text::io_text};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::SystemTime;

/// A program that opens a file given as its argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalEditor {
    pub name: String,
    pub program: PathBuf,
}

/// Opens a local file in an external editor, or says why it cannot.
pub type Launcher = Rc<dyn Fn(&ExternalEditor, &Path) -> Result<(), String>>;

/// Program files by lower-case name, for a choice made by hand.
const NAMES: [(&str, &str); 16] = [
    ("code", "VS Code"),
    ("cursor", "Cursor"),
    ("windsurf", "Windsurf"),
    ("vscodium", "VSCodium"),
    ("zed", "Zed"),
    ("sublime_text", "Sublime Text"),
    ("notepad++", "Notepad++"),
    ("phpstorm64", "PhpStorm"),
    ("webstorm64", "WebStorm"),
    ("idea64", "IntelliJ IDEA"),
    ("pycharm64", "PyCharm"),
    ("goland64", "GoLand"),
    ("rider64", "Rider"),
    ("rubymine64", "RubyMine"),
    ("clion64", "CLion"),
    ("notepad", mark!("Блокнот")),
];

impl ExternalEditor {
    /// The editor a person picked, or why the file cannot be one.
    pub fn picked(program: &Path) -> Result<Self, String> {
        // A batch file would go through a shell, a document through whatever
        // opens it.
        let right = |wanted| {
            program
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(wanted))
        };
        if cfg!(windows) && !right("exe") {
            return Err(t!("Нужна программа: файл .exe.").into());
        }
        if !program.is_absolute() || !(program.is_file() || right("app")) {
            return Err(t!("Такой программы нет.").into());
        }
        Ok(Self::at(program))
    }

    /// The editor at this path, named even when it is not there any more.
    pub fn at(program: &Path) -> Self {
        let stem = program
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let known = NAMES
            .iter()
            .find(|(file, _)| file.eq_ignore_ascii_case(&stem));
        Self {
            name: known.map_or(stem, |(_, name)| boxfish_lang::get(name).to_string()),
            program: program.into(),
        }
    }
}

/// The VS Code executable among the folders of `path`, then the usual places.
/// On Windows `code` is a batch file, so the program next to it is started
/// directly and no shell is involved.
fn find_code(path: Option<OsString>, usual: &[PathBuf], windows: bool) -> Option<PathBuf> {
    for dir in path.iter().flat_map(std::env::split_paths) {
        // A relative entry would run whatever lies in the current folder.
        if !dir.is_absolute() {
            continue;
        }
        if windows {
            let exe = dir.join("Code.exe");
            if exe.is_file() {
                return Some(exe);
            }
            if dir.join("code.cmd").is_file()
                && let Some(exe) = dir.parent().map(|p| p.join("Code.exe"))
                && exe.is_file()
            {
                return Some(exe);
            }
        } else {
            let code = dir.join("code");
            if code.is_file() {
                return Some(code);
            }
        }
    }
    usual.iter().find(|p| p.is_file()).cloned()
}

/// The editors found on this computer, the most fitting first.
pub fn installed_editors() -> Vec<ExternalEditor> {
    let base = |name| std::env::var_os(name).map(PathBuf::from);
    if cfg!(windows) {
        return windows_editors(
            std::env::var_os("PATH"),
            base("LOCALAPPDATA"),
            [base("ProgramFiles"), base("ProgramFiles(x86)")],
            base("SystemRoot"),
        );
    }
    let mut found = Vec::new();
    let usual = ["/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code".into()];
    found.extend(find_code(std::env::var_os("PATH"), &usual, false));
    if cfg!(target_os = "macos") {
        for app in [
            "Cursor",
            "Windsurf",
            "VSCodium",
            "Zed",
            "Sublime Text",
            "PhpStorm",
        ] {
            let app = PathBuf::from(format!("/Applications/{app}.app"));
            found.extend(app.is_dir().then_some(app));
        }
    }
    found.iter().map(|path| ExternalEditor::at(path)).collect()
}

fn windows_editors(
    path: Option<OsString>,
    local: Option<PathBuf>,
    programs: [Option<PathBuf>; 2],
    system: Option<PathBuf>,
) -> Vec<ExternalEditor> {
    let mine = local.map(|local| local.join("Programs"));
    let roots: Vec<PathBuf> = mine
        .into_iter()
        .chain(programs.into_iter().flatten())
        .collect();
    let at = |rest: &str| roots.iter().map(|root| root.join(rest)).collect::<Vec<_>>();
    let mut found: Vec<PathBuf> = find_code(path, &at("Microsoft VS Code/Code.exe"), true)
        .into_iter()
        .collect();
    for rest in [
        "cursor/Cursor.exe",
        "Windsurf/Windsurf.exe",
        "VSCodium/VSCodium.exe",
        "Zed/Zed.exe",
        "Sublime Text/sublime_text.exe",
        "Notepad++/notepad++.exe",
    ] {
        found.extend(at(rest).into_iter().find(|exe| exe.is_file()));
    }
    // JetBrains keeps the version in the name of the folder.
    for root in roots
        .iter()
        .flat_map(|root| [root.clone(), root.join("JetBrains")])
    {
        let folders = std::fs::read_dir(root).into_iter().flatten().flatten();
        for folder in folders {
            let bin = folder.path().join("bin");
            let exes = NAMES.iter().filter(|(file, _)| file.ends_with("64"));
            found.extend(
                exes.map(|(file, _)| bin.join(format!("{file}.exe")))
                    .filter(|exe| exe.is_file()),
            );
        }
    }
    found.extend(
        system
            .map(|system| system.join("System32/notepad.exe"))
            .filter(|exe| exe.is_file()),
    );
    // With "/" from the lists above the path would look odd on the screen.
    found
        .iter()
        .map(|path| ExternalEditor::at(&path.components().collect::<PathBuf>()))
        .collect()
}

/// Starts the editor on `file`. The path is passed as an argument, never
/// through a shell.
pub fn launch_editor(editor: &ExternalEditor, file: &Path) -> Result<(), String> {
    let name = &editor.name;
    if !editor.program.exists() {
        return Err(t!(
            "{name} не найден. Выбери другой редактор: «Настройки», раздел «Файлы».",
            name = name
        ));
    }
    // An application of macOS is a folder that only the system can start.
    let mut command = if editor.program.is_dir() {
        let mut open = Command::new("/usr/bin/open");
        open.arg("-a").arg(&editor.program);
        open
    } else {
        Command::new(&editor.program)
    };
    let mut child = command
        .arg(file)
        // Set in terminals inside VS Code; it would start Code.exe as Node.
        .env_remove("ELECTRON_RUN_AS_NODE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| t!("Не удалось запустить {}: {}", name, io_text(&error)))?;
    // Reaped so that no zombie stays behind on Unix.
    std::thread::spawn(move || child.wait());
    Ok(())
}

pub(crate) fn default_launcher() -> Launcher {
    Rc::new(launch_editor)
}

/// A folder of its own for one file taken from the server.
pub(crate) struct Copy {
    dir: PathBuf,
    pub file: PathBuf,
    /// The contents the server is known to have.
    pub synced: Vec<u8>,
}

impl Copy {
    pub fn create(remote: &str, data: Vec<u8>) -> Result<Self, SshError> {
        let local = |error: std::io::Error| SshError::Local(error.to_string());
        let root = std::env::temp_dir().join("boxfish-edit");
        let dir = root.join(new_id());
        std::fs::create_dir_all(&dir).map_err(local)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let only_me = std::fs::Permissions::from_mode(0o700);
            std::fs::set_permissions(&dir, only_me).map_err(local)?;
        }
        let file = dir.join(paths::safe_local_name(paths::file_name(remote)));
        std::fs::write(&file, &data).map_err(local)?;
        Ok(Self {
            dir,
            file,
            synced: data,
        })
    }

    /// When the file last changed and how long it is.
    pub fn mark(&self) -> Option<(SystemTime, u64)> {
        let meta = std::fs::metadata(&self.file).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    }

    /// Whether everything in the file is also on the server.
    pub fn is_synced(&self) -> bool {
        std::fs::read(&self.file).map_or(true, |data| data == self.synced)
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        // Changes that never reached the server are not thrown away.
        if self.is_synced() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_program_behind_the_batch_file() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::fs::write(bin.join("code.cmd"), "").unwrap();
        let path = Some(std::env::join_paths([Path::new("."), &bin]).unwrap());
        assert_eq!(find_code(path.clone(), &[], true), None);
        std::fs::write(dir.path().join("Code.exe"), "").unwrap();
        assert_eq!(
            find_code(path, &[], true),
            Some(dir.path().join("Code.exe"))
        );
        assert_eq!(find_code(None, &[], true), None);
    }

    #[test]
    fn finds_and_names_the_editors_of_windows() {
        let dir = tempfile::tempdir().unwrap();
        let root = |name: &str| Some(dir.path().join(name));
        for file in [
            "local/Programs/Zed/Zed.exe",
            "programs/Notepad++/notepad++.exe",
            "programs/JetBrains/PhpStorm 2026.3/bin/phpstorm64.exe",
            "system/System32/notepad.exe",
        ] {
            let file = dir.path().join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        let found = windows_editors(
            None,
            root("local"),
            [root("programs"), root("none")],
            root("system"),
        );
        let names: Vec<_> = found.iter().map(|editor| editor.name.as_str()).collect();
        assert_eq!(names, ["Zed", "Notepad++", "PhpStorm", "Блокнот"]);
        assert!(found.iter().all(|editor| editor.program.is_file()));
    }

    #[test]
    fn only_a_program_can_be_picked() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("My Editor.exe");
        assert!(ExternalEditor::picked(&exe).is_err());
        std::fs::write(&exe, "").unwrap();
        assert_eq!(ExternalEditor::picked(&exe).unwrap().name, "My Editor");
        assert!(ExternalEditor::picked(Path::new("My Editor.exe")).is_err());
        if cfg!(windows) {
            let script = dir.path().join("edit.cmd");
            std::fs::write(&script, "").unwrap();
            assert!(ExternalEditor::picked(&script).is_err());
        }
        std::fs::remove_file(&exe).unwrap();
        let error = launch_editor(&ExternalEditor::at(&exe), Path::new("a.txt")).unwrap_err();
        assert!(error.starts_with("My Editor не найден"), "{error}");
    }

    #[test]
    fn unsent_changes_are_kept() {
        let copy = Copy::create("/srv/con", b"a".to_vec()).unwrap();
        let (dir, file) = (copy.dir.clone(), copy.file.clone());
        assert_eq!(file, dir.join("_con"));
        drop(copy);
        assert!(!dir.exists());

        let copy = Copy::create("/srv/a.txt", b"a".to_vec()).unwrap();
        let (dir, file) = (copy.dir.clone(), copy.file.clone());
        std::fs::write(&file, "b").unwrap();
        drop(copy);
        assert!(file.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
