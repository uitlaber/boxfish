//! Local operations receive only paths from the computer tree. Disk access,
//! including checks of aliases and mount points, belongs on a worker thread.
use super::{Naming, local, paths};
use boxfish_core::ssh::SshError;
use std::{
    io,
    path::{Path, PathBuf},
};

pub(super) fn protected(path: &str, home: &str) -> bool {
    path == "/"
        || (cfg!(windows) && paths::parent(path) == "/")
        || (cfg!(target_os = "macos") && paths::parent(path) == "/Volumes")
        || paths::is_within(&home.to_lowercase(), &path.to_lowercase())
}

pub(super) fn failure(e: io::Error) -> SshError {
    if e.kind() == io::ErrorKind::AlreadyExists {
        SshError::Local(t!("Такое имя уже есть в этой папке").into())
    } else {
        SshError::Local(boxfish_core::text::io_text(&e))
    }
}

pub(super) fn mutable_path(path: &str, home: &str) -> Result<PathBuf, SshError> {
    let denied = || {
        SshError::Local(
            t!("Нельзя изменить корень диска, домашнюю папку или папку выше неё").into(),
        )
    };
    if protected(path, home) {
        return Err(denied());
    }
    let item = local::native(path);
    if !item.is_absolute() || item.parent().is_none() {
        return Err(denied());
    }
    let meta = std::fs::symlink_metadata(&item).map_err(failure)?;
    #[cfg(windows)]
    if meta.is_symlink() && mounted_volume(&item) {
        return Err(denied());
    }
    // A link itself can be moved without touching its target.
    if meta.is_dir() && !meta.is_symlink() {
        let real = item.canonicalize().map_err(failure)?;
        let home = local::native(home).canonicalize().map_err(failure)?;
        if real.parent().is_none() || home.starts_with(&real) {
            return Err(denied());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.dev()
                != std::fs::metadata(item.parent().ok_or_else(denied)?)
                    .map_err(failure)?
                    .dev()
            {
                return Err(denied());
            }
        }
    }
    Ok(item)
}

// A Windows volume can be mounted at a folder instead of a drive letter.
// Its reparse point would otherwise be treated like an ordinary link.
#[cfg(windows)]
fn mounted_volume(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
    let mount: Vec<_> = path
        .as_os_str()
        .encode_wide()
        .chain([b'\\' as u16, 0])
        .collect();
    let mut name = [0u16; 64];
    // SAFETY: mount ends in a backslash and a NUL. name has capacity for a volume GUID.
    unsafe {
        GetVolumeNameForVolumeMountPointW(mount.as_ptr(), name.as_mut_ptr(), name.len() as u32) != 0
    }
}

pub(super) fn check_name(name: &str) -> Result<(), &'static str> {
    match name {
        "" => Err(t!("Имя не может быть пустым")),
        "." | ".." => Err(t!("Такое имя использовать нельзя")),
        _ if name.contains('/') => Err(t!("В имени не может быть «/»")),
        _ if name.contains('\0') => Err(t!("Такое имя использовать нельзя")),
        _ if name.encode_utf16().count() > 255 => Err(t!("Слишком длинное имя")),
        _ if cfg!(windows)
            && (name.ends_with([' ', '.'])
                || paths::is_device_name(name)
                || name.contains(['\\', ':', '*', '?', '"', '<', '>', '|'])
                || name.chars().any(|c| c < ' ')) =>
        {
            Err(t!("Такое имя использовать нельзя"))
        }
        _ => Ok(()),
    }
}

#[cfg(target_os = "macos")]
use boxfish_core::exclusive::rename as exclusive;

#[cfg(windows)]
fn exclusive(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide = |path: &Path| {
        path.as_os_str()
            .encode_wide()
            .chain([0])
            .collect::<Vec<_>>()
    };
    let (from, to) = (wide(from), wide(to));
    // SAFETY: both paths are NUL terminated. No MOVEFILE_REPLACE_EXISTING.
    if unsafe {
        windows_sys::Win32::Storage::FileSystem::MoveFileExW(from.as_ptr(), to.as_ptr(), 0)
    } != 0
    {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn exclusive(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

fn rename(from: &Path, to: &Path) -> Result<(), SshError> {
    rename_with(from, to, exclusive)
}

fn rename_with(
    from: &Path,
    to: &Path,
    mut exclusive: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<(), SshError> {
    let Err(error) = exclusive(from, to) else {
        return Ok(());
    };
    // Some case-insensitive volumes report the old spelling as occupied.
    // Only try a two-step change when no directory entry has the new spelling.
    if error.kind() != io::ErrorKind::AlreadyExists
        || from.as_os_str().to_string_lossy().to_lowercase()
            != to.as_os_str().to_string_lossy().to_lowercase()
    {
        return Err(failure(error));
    }
    let parent = from.parent().ok_or_else(|| failure(error))?;
    for entry in std::fs::read_dir(parent).map_err(failure)? {
        if Some(entry.map_err(failure)?.file_name().as_os_str()) == to.file_name() {
            return Err(failure(io::ErrorKind::AlreadyExists.into()));
        }
    }
    let temp = parent.join(format!(".boxfish-{}", boxfish_core::model::new_id()));
    exclusive(from, &temp).map_err(failure)?;
    if let Err(e) = exclusive(&temp, to) {
        if exclusive(&temp, from).is_err() {
            return Err(SshError::Local(t!(
                "Не удалось вернуть прежнее имя. Файл сохранён как «{}»",
                temp.display()
            )));
        }
        return Err(failure(e));
    }
    Ok(())
}

pub(super) fn edit(naming: Naming, name: &str, home: &str) -> Result<(), SshError> {
    check_name(name).map_err(|text| SshError::Local(text.into()))?;
    match naming {
        Naming::Rename { path } => {
            let source = mutable_path(&path, home)?;
            rename(&source, &source.with_file_name(name))
        }
        Naming::New { dir, folder } => {
            let parent = local::native(&dir);
            if !parent.is_absolute() {
                return Err(SshError::NotFound(dir));
            }
            let path = parent.join(name);
            // Both refuse a taken name, a link included, without following it.
            if folder {
                std::fs::create_dir(path)
            } else {
                std::fs::File::create_new(path).map(drop)
            }
            .map_err(failure)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{check_name, mutable_path, protected};
    #[test]
    fn local_names_and_protected_folders() {
        for name in ["", ".", "..", "a/b", "a\0b"] {
            assert!(check_name(name).is_err());
        }
        for name in ["con.txt", "a:stream", "a\\b", "ends.", "CON ", "a?"] {
            assert_eq!(check_name(name).is_err(), cfg!(windows));
        }
        assert!(mutable_path("relative/file", "/home/demo").is_err());
        let home = "/C:/Users/demo";
        for path in ["/", "/C:", "/C:/Users", home] {
            assert!(protected(path, home));
        }
        assert!(!protected("/C:/Users/dem", home));
        assert!(!protected("/C:/Users/demo/sub", home));
        #[cfg(target_os = "macos")]
        assert!(protected("/Volumes/Demo", home));
    }
    #[cfg(unix)]
    #[test]
    fn protected_folder_through_an_alias() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("user/home");
        std::fs::create_dir_all(&home).unwrap();
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(temp.path(), &alias).unwrap();
        for path in [alias.join("user"), alias.join("user/home")] {
            assert!(mutable_path(path.to_str().unwrap(), home.to_str().unwrap()).is_err());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn rename_file_and_folder_with_case_changes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("draft"), b"contents").unwrap();
        std::fs::create_dir(root.join("folder")).unwrap();
        std::fs::write(root.join("folder/item"), b"nested").unwrap();
        for (source, name) in [
            ("draft", "final"),
            ("folder", "archive"),
            ("final", "FINAL"),
            ("archive", "ARCHIVE"),
        ] {
            super::rename(&root.join(source), &root.join(name)).unwrap();
            assert!(
                std::fs::read_dir(root)
                    .unwrap()
                    .any(|entry| entry.unwrap().file_name() == name)
            );
        }
        assert_eq!(std::fs::read(root.join("FINAL")).unwrap(), b"contents");
        assert_eq!(std::fs::read(root.join("ARCHIVE/item")).unwrap(), b"nested");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn case_change_preserves_data_on_each_failure() {
        use std::{fs, io};
        for fail_at in [2, 3, 4] {
            let dir = tempfile::tempdir().unwrap();
            let from = dir.path().join("draft");
            let to = dir.path().join("DRAFT");
            fs::write(&from, b"mine").unwrap();
            let names = || {
                dir.path()
                    .read_dir()
                    .unwrap()
                    .map(|e| e.unwrap().file_name())
                    .collect::<std::collections::BTreeSet<_>>()
            };
            let original = names();
            let mut step = 0;
            let result = super::rename_with(&from, &to, |a, b| {
                step += 1;
                match step {
                    1 => Err(io::ErrorKind::AlreadyExists.into()),
                    2 if fail_at == 2 => Err(io::ErrorKind::PermissionDenied.into()),
                    3 => {
                        if fail_at == 4 {
                            fs::write(&from, b"theirs")?;
                        }
                        Err(io::ErrorKind::PermissionDenied.into())
                    }
                    _ => super::exclusive(a, b),
                }
            });
            let error = result.unwrap_err();
            if fail_at == 4 {
                let saved = fs::read_dir(dir.path())
                    .unwrap()
                    .flatten()
                    .find(|entry| entry.file_name().to_string_lossy().starts_with(".boxfish-"))
                    .unwrap();
                assert!(error.to_string().contains(saved.path().to_str().unwrap()));
                assert_eq!(fs::read(saved.path()).unwrap(), b"mine");
                assert_eq!(fs::read(from).unwrap(), b"theirs");
            } else {
                assert_eq!(fs::read(from).unwrap(), b"mine");
                assert_eq!(names(), original, "failure step {fail_at}");
            }
        }
    }
}
