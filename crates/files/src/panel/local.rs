//! The computer uses the same slash-separated tree as the server. On Windows
//! its virtual root holds the drives, so /D:/work has /D: and / as ancestors.
use super::*;
use std::path::{Path, PathBuf};

pub(super) fn native(path: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let mut path = path.trim_start_matches('/').replace('/', "\\");
        if path.ends_with(':') {
            path.push('\\');
        }
        path.into()
    }
    #[cfg(not(windows))]
    path.into()
}

pub(super) fn resolve(input: &str, current: &str, home: &str) -> String {
    #[cfg(windows)]
    {
        let text = input.trim().replace('\\', "/");
        if text.as_bytes().get(1) == Some(&b':') {
            return paths::resolve(&format!("/{text}"), current, home);
        }
        paths::resolve(&text, current, home)
    }
    #[cfg(not(windows))]
    paths::resolve(input, current, home)
}

fn error(dir: &str, e: std::io::Error) -> SshError {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => SshError::PermissionDenied(dir.into()),
        std::io::ErrorKind::NotFound => SshError::NotFound(dir.into()),
        _ => SshError::Local(boxfish_core::text::io_text(&e)),
    }
}

/// A folder that is not there, told apart from one whose drive is away.
/// Asked here, on the worker that reads the folder.
fn missing(dir: &str, e: std::io::Error) -> SshError {
    let gone = e.kind() == std::io::ErrorKind::NotFound
        && std::fs::metadata(volume(dir))
            .is_err_and(|e| e.kind() != std::io::ErrorKind::PermissionDenied);
    if gone {
        SshError::Local(boxfish_core::text::io_text(&e))
    } else {
        error(dir, e)
    }
}

/// The drive or mounted volume `dir` lies on.
fn volume(dir: &str) -> PathBuf {
    let parts = if cfg!(windows) {
        1
    } else if dir.starts_with("/Volumes/") {
        2
    } else {
        0
    };
    let kept: Vec<&str> = dir.split('/').skip(1).take(parts).collect();
    native(&format!("/{}", kept.join("/")))
}

/// Resolve the folder picked by the user once, before any questions.
pub(super) fn destination(path: &Path) -> Result<PathBuf, SshError> {
    if !path.is_absolute() {
        return Err(SshError::NotFound(path.display().to_string()));
    }
    path.canonicalize()
        .map_err(|e| error(&path.to_string_lossy(), e))
}

pub(super) fn check_dir(path: &Path) -> Result<(), SshError> {
    if destination(path)? != path {
        return Err(SshError::Local(t!("Нельзя записать файл по ссылке").into()));
    }
    Ok(())
}

pub(super) fn list(dir: &str, _hidden: bool) -> Result<Vec<FileEntry>, SshError> {
    #[cfg(windows)]
    if dir == "/" {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetLogicalDrives() -> u32;
        }
        // The bit mask needs no pointers and does not open removable media.
        let drives = unsafe { GetLogicalDrives() };
        if drives == 0 {
            return Err(error(dir, std::io::Error::last_os_error()));
        }
        return Ok((b'A'..=b'Z')
            .filter(|c| drives & (1 << (c - b'A')) != 0)
            .map(|c| {
                let name = format!("{}:", char::from(c));
                FileEntry {
                    path: join("/", &name),
                    name,
                    kind: FileKind::Dir,
                    size: 0,
                    modified: None,
                    permissions: None,
                    target_is_dir: false,
                }
            })
            .collect());
    }
    let mut entries = Vec::new();
    for item in std::fs::read_dir(native(dir)).map_err(|e| missing(dir, e))? {
        let item = item.map_err(|e| error(dir, e))?;
        let Ok(name) = item.file_name().into_string() else {
            continue;
        };
        let meta = match item.metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(error(dir, e)),
        };
        #[cfg(windows)]
        if !_hidden && std::os::windows::fs::MetadataExt::file_attributes(&meta) & 2 != 0 {
            continue;
        }
        let kind = kind(&meta);
        entries.push(FileEntry {
            path: join(dir, &name),
            name,
            kind,
            size: meta.len(),
            modified: meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64),
            permissions: None,
            target_is_dir: kind == FileKind::Symlink && item.path().is_dir(),
        });
    }
    Ok(entries)
}

// On Windows the standard library checks the name-surrogate tag
// (symlinks and junctions), unlike the generic reparse point attribute.
pub(super) fn kind(meta: &std::fs::Metadata) -> FileKind {
    if meta.is_symlink() {
        FileKind::Symlink
    } else if meta.is_dir() {
        FileKind::Dir
    } else if meta.is_file() {
        FileKind::File
    } else {
        FileKind::Other
    }
}

impl FilesPanel {
    pub fn computer(&self, home: &Path, cx: &mut Context<Self>) -> Self {
        let mut local = Self::empty(self.sftp.clone(), self.server.clone(), false, cx);
        local.local = true;
        local.home = resolve(&home.to_string_lossy(), "/", "/");
        local.set_root(local.home.clone(), cx);
        local
    }

    /// A transfer can finish while the computer is hidden. Do not retry
    /// denied folders until the person asks to read them again.
    pub fn refresh_visible(&mut self, cx: &mut Context<Self>) {
        for dir in self.tree.open_dirs() {
            if self.tree.entries(&dir).is_some() {
                self.load(dir, cx);
            }
        }
    }

    pub fn pair(&mut self, peer: Option<&Entity<Self>>, cx: &mut Context<Self>) {
        self.peer = peer.map(Entity::downgrade);
        cx.notify();
    }

    pub(super) fn reveal(&self, cx: &App) {
        let path = self.tree.cursor().map_or(self.tree.root(), |e| &e.path);
        if !path.is_empty() && !(cfg!(windows) && path == "/") {
            cx.reveal_path(&native(path));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SshError, error, list, resolve, volume};
    #[test]
    fn inaccessible_and_missing_folders() {
        let temp = tempfile::tempdir().unwrap();
        let dir = resolve(&temp.path().to_string_lossy(), "/", "/");
        assert!(list(&dir, false).unwrap().is_empty());
        assert!(matches!(
            error(&dir, std::io::ErrorKind::PermissionDenied.into()),
            SshError::PermissionDenied(_)
        ));
        drop(temp);
        assert!(matches!(list(&dir, false), Err(SshError::NotFound(_))));
    }
    #[cfg(windows)]
    #[test]
    fn missing_folder_and_missing_drive() {
        assert_eq!(volume("/C:/work/sub").to_str(), Some("C:\\"));
        let drives = list("/", true).unwrap();
        let free = ('A'..='Z')
            .rev()
            .find(|c| !drives.iter().any(|d| d.name == format!("{c}:")))
            .unwrap();
        assert!(matches!(
            list(&format!("/{free}:/work"), false),
            Err(SshError::Local(_))
        ));
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn missing_folder_and_missing_volume() {
        assert_eq!(volume("/Volumes/Demo/sub").to_str(), Some("/Volumes/Demo"));
        assert!(matches!(
            list("/Volumes/boxfish-no-such-volume/sub", false),
            Err(SshError::Local(_))
        ));
    }
}
