//! What the panel, the editor and the VS Code bridge share on top of SFTP:
//! careful saving and walking folders.

use crate::paths;
use boxfish_core::ssh::{FileEntry, FileKind, Sftp, SshError};
use boxfish_core::text::io_text;
use boxfish_core::versions::Versions;
use gpui_kit::BackgroundExecutor;
use std::path::{Path, PathBuf};

/// Time and size: how a change made by someone else is noticed.
///
/// SFTP reports whole seconds, so a change of the same size within the same
/// second as ours goes unnoticed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub modified: Option<i64>,
    pub size: u64,
}

impl From<&FileEntry> for Stamp {
    fn from(entry: &FileEntry) -> Self {
        Self {
            modified: entry.modified,
            size: entry.size,
        }
    }
}

/// Follows symlinks to the file they lead to.
pub async fn resolve_link(sftp: &Sftp, path: &str) -> Result<FileEntry, SshError> {
    let mut entry = sftp.stat(path).await?;
    for _ in 0..8 {
        if entry.kind != FileKind::Symlink {
            break;
        }
        let target = sftp.read_link(entry.path.clone()).await?;
        let next = paths::resolve(&target, paths::parent(&entry.path), "/");
        entry = sftp.stat(next).await?;
    }
    Ok(entry)
}

/// The stamp of the file behind `path`, or `None` when there is none.
pub async fn stamp(sftp: &Sftp, path: &str) -> Result<Option<Stamp>, SshError> {
    match resolve_link(sftp, path).await {
        Ok(entry) => Ok(Some(Stamp::from(&entry))),
        Err(SshError::NotFound(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The file behind `path` as it is now, or `None` when there is none.
pub async fn look(
    sftp: &Sftp,
    path: &str,
    limit: u64,
) -> Result<Option<(Stamp, Vec<u8>)>, SshError> {
    let fetched = async {
        let entry = resolve_link(sftp, path).await?;
        let data = sftp.read_file(entry.path.clone(), limit).await?;
        Ok((Stamp::from(&entry), data))
    };
    match fetched.await {
        Ok(found) => Ok(Some(found)),
        Err(SshError::NotFound(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// What the server's copy has to look like for a save to go ahead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expect {
    /// The stamp and the [`print_of`] of the contents we last saw. A change of the
    /// same size within one second leaves the stamp alone.
    Unchanged(Stamp, u64),
    /// The person chose to overwrite whatever is there.
    Anything,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Saved {
    Done(Stamp),
    /// Someone changed or removed the file; nothing was written.
    Changed,
    /// Only writing straight into the file would work; nothing was written.
    NeedsInPlace,
    Failed(SshError),
}

impl Expect {
    /// Exactly what the person was shown, or whatever is there when the file
    /// was gone.
    pub fn shown(seen: &Option<(Stamp, Vec<u8>)>) -> Self {
        match seen {
            Some((stamp, data)) => Self::Unchanged(*stamp, print_of(data)),
            None => Self::Anything,
        }
    }
}

/// Tells two contents apart, for noticing changes only.
pub fn print_of(data: &[u8]) -> u64 {
    use std::hash::{DefaultHasher, Hasher as _};
    let mut hasher = DefaultHasher::new();
    hasher.write(data);
    hasher.finish()
}

/// The largest file whose old contents are kept.
const KEEP_LIMIT: u64 = 50 * 1024 * 1024;

/// Where the old contents go before a file is written over.
pub struct Keep {
    versions: Versions,
    executor: BackgroundExecutor,
}

impl Keep {
    /// `None` when old contents are not to be kept.
    pub fn new(versions: &Option<Versions>, executor: &BackgroundExecutor) -> Option<Self> {
        let versions = versions.clone().filter(|versions| versions.on)?;
        Some(Self {
            versions,
            executor: executor.clone(),
        })
    }

    pub async fn store(self, path: String, before: Vec<u8>) -> std::io::Result<()> {
        let versions = self.versions;
        self.executor
            .spawn(async move { versions.keep(&path, &before, now_ms()) })
            .await
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

pub async fn save(
    sftp: Sftp,
    path: String,
    data: Vec<u8>,
    expect: Expect,
    in_place: bool,
    keep: Option<Keep>,
) -> Saved {
    // Read before the check below: what is kept is then what gets replaced.
    let before = match (&keep, expect) {
        (None, Expect::Anything) => None,
        _ => match sftp.read_file(path.clone(), KEEP_LIMIT).await {
            Ok(before) => Some(before),
            Err(SshError::NotFound(_)) => None,
            // It was small enough to be opened.
            Err(SshError::TooLarge { .. }) if expect != Expect::Anything => return Saved::Changed,
            Err(error) => return Saved::Failed(error),
        },
    };
    if let Expect::Unchanged(expected, print) = expect {
        if before.as_deref().map(print_of) != Some(print) {
            return Saved::Changed;
        }
        match stamp(&sftp, &path).await {
            Ok(now) if now == Some(expected) => {}
            Ok(_) => return Saved::Changed,
            Err(error) => return Saved::Failed(error),
        }
    }
    if let (Some(keep), Some(before)) = (keep, before)
        && before != data
        && let Err(error) = keep.store(path.clone(), before).await
    {
        return Saved::Failed(SshError::Local(t!(
            "файл на сервере не изменён, потому что его прежняя версия не записалась на этот \
             компьютер ({}). Хранение версий можно выключить в «Настройках», раздел «Файлы»",
            io_text(&error)
        )));
    }
    let size = data.len() as u64;
    let written = match in_place {
        true => sftp.write_file_in_place(path.clone(), data).await,
        false => sftp.write_file(path.clone(), data).await,
    };
    match written {
        Ok(()) => {}
        Err(SshError::WouldOverwriteInPlace(_)) => return Saved::NeedsInPlace,
        Err(error) => return Saved::Failed(error),
    }
    // The write succeeded even if the server now fails to describe the file.
    let now = stamp(&sftp, &path).await.ok().flatten();
    Saved::Done(now.unwrap_or(Stamp {
        modified: None,
        size,
    }))
}

/// Everything under a remote folder, parents before children. Paths are
/// relative to it, one name per element. Links to folders are not entered.
pub async fn walk_remote(
    sftp: &Sftp,
    root: &str,
    limit: usize,
) -> Result<Vec<(Vec<String>, FileEntry)>, SshError> {
    let mut out = Vec::new();
    let mut pending = vec![(Vec::<String>::new(), root.to_string())];
    while let Some((prefix, dir)) = pending.pop() {
        for entry in sftp.list(dir).await? {
            if matches!(entry.name.as_str(), "" | "." | "..") || entry.name.contains('/') {
                continue;
            }
            let mut relative = prefix.clone();
            relative.push(entry.name.clone());
            if entry.kind == FileKind::Dir {
                pending.push((relative.clone(), entry.path.clone()));
            }
            out.push((relative, entry));
            if out.len() >= limit {
                return Ok(out);
            }
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalItem {
    pub path: PathBuf,
    /// `/`-separated, relative to the folder being uploaded into.
    pub relative: String,
    pub dir: bool,
    pub size: u64,
}

/// A dropped file or folder with everything in it, parents first. Links to
/// folders are skipped so that a loop cannot make this endless.
pub fn walk_local(top: &Path, name: &str) -> std::io::Result<Vec<LocalItem>> {
    let mut out = Vec::new();
    let mut pending = vec![(top.to_path_buf(), name.to_string())];
    while let Some((path, relative)) = pending.pop() {
        let meta = std::fs::symlink_metadata(&path)?;
        let (meta, link) = match meta.file_type().is_symlink() {
            true => (std::fs::metadata(&path)?, true),
            false => (meta, false),
        };
        if meta.is_dir() {
            if link {
                continue;
            }
            out.push(LocalItem {
                path: path.clone(),
                relative: relative.clone(),
                dir: true,
                size: 0,
            });
            for child in std::fs::read_dir(&path)? {
                let child = child?;
                let name = child.file_name().to_string_lossy().into_owned();
                pending.push((child.path(), format!("{relative}/{name}")));
            }
        } else {
            out.push(LocalItem {
                path,
                relative,
                dir: false,
                size: meta.len(),
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_a_local_folder_parents_first() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("a/b")).unwrap();
        std::fs::write(dir.path().join("a/b/c.txt"), "12345").unwrap();
        let items = walk_local(&dir.path().join("a"), "a").unwrap();
        let shown: Vec<_> = items
            .iter()
            .map(|i| (i.relative.as_str(), i.dir, i.size))
            .collect();
        assert_eq!(
            shown,
            [("a", true, 0), ("a/b", true, 0), ("a/b/c.txt", false, 5)]
        );
    }
}
