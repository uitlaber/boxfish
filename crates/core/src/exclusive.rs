//! Publish a local file or rename an entry without replacing an occupied name.
use std::{fs, io, path::Path};

fn native(from: &Path, to: &Path) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both C strings live through this call. RENAME_EXCL checks
    // occupancy as part of the rename itself.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    native(from, to).or_else(|error| fallback(from, to, error, |a, b| fs::rename(a, b)))
}

pub(crate) fn persist_new(part: tempfile::TempPath, to: &Path) -> io::Result<()> {
    let Err(error) = part.persist_noclobber(to) else {
        return Ok(());
    };
    let mut part = error.path;
    fallback(&part, to, error.error, |a, b| fs::rename(a, b))?;
    part.disable_cleanup(true);
    Ok(())
}

fn fallback(
    from: &Path,
    to: &Path,
    error: io::Error,
    replace: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    if !matches!(error.raw_os_error(), Some(libc::ENOTSUP | libc::EOPNOTSUPP)) {
        return Err(error);
    }
    // exFAT supports neither RENAME_EXCL nor hard links. Claim the name
    // atomically, including when a case-only rename aliases the source.
    let folder = fs::symlink_metadata(from)?.is_dir();
    let reservation = if folder {
        fs::create_dir(to)?;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(to)?
    } else {
        fs::File::create_new(to)?
    };
    // Keep the handle open so the inode cannot be reused during cleanup.
    let still_ours = || {
        let held = reservation.metadata()?;
        let entry = fs::symlink_metadata(to)?;
        Ok::<_, io::Error>(
            held.dev() == entry.dev() && held.ino() == entry.ino() && (folder || entry.len() == 0),
        )
    };
    if !still_ours()? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    replace(from, to).inspect_err(|_| {
        if still_ours().unwrap_or(false) {
            let _ = if folder {
                fs::remove_dir(to)
            } else {
                fs::remove_file(to)
            };
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn unsupported() -> io::Error {
        io::Error::from_raw_os_error(libc::ENOTSUP)
    }
    fn simulate(from: &Path, to: &Path) -> io::Result<()> {
        fallback(from, to, unsupported(), |a, b| fs::rename(a, b))
    }

    #[test]
    fn reserves_files_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        fs::write(&a, b"mine").unwrap();
        simulate(&a, &b).unwrap();
        assert_eq!(fs::read(&b).unwrap(), b"mine");
        fs::create_dir(&a).unwrap();
        fs::rename(&b, a.join("data")).unwrap();
        simulate(&a, &b).unwrap();
        assert_eq!(fs::read(b.join("data")).unwrap(), b"mine");
    }

    #[test]
    fn rejects_existing_and_late_names() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        fs::write(&a, b"mine").unwrap();
        // Another writer wins between the native attempt and reservation.
        let error = io::Error::from_raw_os_error(libc::EOPNOTSUPP);
        fs::write(&b, b"theirs").unwrap();
        let err = fallback(&a, &b, error, |_, _| panic!()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(
            simulate(&a, &b).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&b).unwrap(), b"theirs");
        fs::remove_file(&b).unwrap();
        fs::create_dir(&b).unwrap();
        assert_eq!(
            simulate(&a, &b).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(b.is_dir());
        assert_eq!(fs::read(&a).unwrap(), b"mine");
    }

    #[test]
    fn case_alias_requests_two_steps_on_case_insensitive_volumes() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("draft");
        let b = dir.path().join("DRAFT");
        fs::write(&a, b"mine").unwrap();
        if b.exists() {
            assert_eq!(
                simulate(&a, &b).unwrap_err().kind(),
                io::ErrorKind::AlreadyExists
            );
            let temp = dir.path().join("intermediate");
            simulate(&a, &temp).unwrap();
            simulate(&temp, &b).unwrap();
        } else {
            simulate(&a, &b).unwrap();
        }
        assert_eq!(fs::read(&b).unwrap(), b"mine");
        assert_eq!(
            fs::read_dir(dir.path())
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .file_name(),
            "DRAFT"
        );
    }

    #[test]
    fn failed_rename_cleans_only_its_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        for folder in [false, true] {
            if folder {
                fs::create_dir(&a).unwrap();
            } else {
                fs::write(&a, b"mine").unwrap();
            }
            let err = fallback(&a, &b, unsupported(), |_, dest| {
                assert_eq!(dest.is_dir(), folder);
                Err(io::ErrorKind::PermissionDenied.into())
            })
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            assert!(!b.exists());
            assert!(a.exists());
            if !folder {
                fallback(&a, &b, unsupported(), |_, dest| {
                    fs::remove_file(dest)?;
                    fs::write(dest, b"other")?;
                    Err(io::ErrorKind::PermissionDenied.into())
                })
                .unwrap_err();
                assert_eq!(fs::read(&b).unwrap(), b"other");
                fs::remove_file(&b).unwrap();
                fs::remove_file(&a).unwrap();
            }
        }
    }
}
