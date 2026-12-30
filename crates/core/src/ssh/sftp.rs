//! Files on the server over SFTP. Remote paths are `/`-separated strings.

use super::session::{ExecOptions, Life, Session, confirmed};
use super::{Events, SshError, Task, runtime};
use russh::Channel;
use russh::client::Msg;
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::fs::{File, Metadata};
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinSet;

#[derive(Clone, Copy, PartialEq)]
enum WriteMode {
    New,
    Replace,
    InPlace,
    Edit,
    EditInPlace,
}

const CHUNK: usize = 64 * 1024;
const REPLY_TIMEOUT_SECS: u64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub kind: FileKind,
    pub size: u64,
    /// Unix seconds.
    pub modified: Option<i64>,
    /// Unix permission bits, for example `0o644`.
    pub permissions: Option<u32>,
    /// For a symlink: whether it leads to a folder.
    pub target_is_dir: bool,
}

impl FileEntry {
    fn new(name: String, path: String, attrs: &Metadata) -> Self {
        let kind = if attrs.is_dir() {
            FileKind::Dir
        } else if attrs.is_symlink() {
            FileKind::Symlink
        } else if attrs.is_regular() {
            FileKind::File
        } else {
            FileKind::Other
        };
        Self {
            name,
            path,
            kind,
            size: attrs.size.unwrap_or(0),
            modified: attrs.mtime.map(i64::from),
            permissions: attrs.permissions.map(|mode| mode & 0o7777),
            target_is_dir: false,
        }
    }

    /// A folder, or a symlink to one: something that can be opened as a folder.
    pub fn opens_as_dir(&self) -> bool {
        self.kind == FileKind::Dir || self.target_is_dir
    }

    /// `rwxr-xr-x`, or an empty string when the server did not say.
    pub fn permissions_text(&self) -> String {
        self.permissions.map(mode_text).unwrap_or_default()
    }
}

/// `rwxr-xr-x`, with the special bits written the way `ls` does.
pub fn mode_text(mode: u32) -> String {
    let mut text: Vec<char> = "rwxrwxrwx"
        .chars()
        .enumerate()
        .map(|(bit, letter)| match mode & (0o400 >> bit) {
            0 => '-',
            _ => letter,
        })
        .collect();
    for (bit, at, letter) in [(0o4000, 2, 's'), (0o2000, 5, 's'), (0o1000, 8, 't')] {
        if mode & bit != 0 {
            text[at] = match text[at] {
                '-' => letter.to_ascii_uppercase(),
                _ => letter,
            };
        }
    }
    text.into_iter().collect()
}

/// Who may do what with a file or a folder, and whose it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileAccess {
    /// Unix permission bits with the special ones, for example `0o4755`.
    pub mode: u32,
    pub dir: bool,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

/// The end of a file that may be growing; see [`Sftp::read_tail`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePart {
    /// Where in the file `data` starts.
    pub start: u64,
    pub data: Vec<u8>,
    /// The size of the whole file.
    pub size: u64,
}

/// The names in the answer of `getent passwd` and `getent group`: the first
/// field of the line with this number in the third.
fn named(answer: &str, id: Option<u32>) -> Option<String> {
    let id = id?.to_string();
    answer.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next().filter(|name| !name.is_empty())?;
        (fields.nth(1) == Some(id.as_str())).then(|| name.to_string())
    })
}

/// Joins a folder and a name with `/`.
pub(crate) fn join(dir: &str, name: &str) -> String {
    match dir.ends_with('/') {
        true => format!("{dir}{name}"),
        false => format!("{dir}/{name}"),
    }
}

/// Splits a path into its folder and its last component.
pub(crate) fn split(path: &str) -> (&str, &str) {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) => ("/", &trimmed[1..]),
        Some(at) => (&trimmed[..at], &trimmed[at + 1..]),
        None => (".", trimmed),
    }
}

/// The SFTP channel itself, shared by every [`Sftp`] of a connection.
pub(crate) struct SftpCore {
    sftp: SftpSession,
    broken: AtomicBool,
}

impl SftpCore {
    pub(crate) async fn open(mut channel: Channel<Msg>, life: &Life) -> Result<Self, SshError> {
        let refused = || SshError::ChannelRefused(t!("на сервере не включён SFTP").into());
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|_| SshError::closed())?;
        if !confirmed(&mut channel, &mut Vec::new()).await? {
            return Err(refused());
        }
        let sftp = SftpSession::new(channel.into_stream())
            .await
            .map_err(|error| {
                life.original(&error);
                SshError::Sftp(sftp_text(&error).into())
            })?;
        sftp.set_timeout(REPLY_TIMEOUT_SECS);
        Ok(Self {
            sftp,
            broken: AtomicBool::new(false),
        })
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }
}

/// File operations on one connection. Clones share the SFTP channel.
#[derive(Clone)]
pub struct Sftp {
    core: Arc<SftpCore>,
    session: Session,
}

/// What the server said, by its code: the message itself is in English.
fn sftp_text(error: &SftpError) -> &'static str {
    match error {
        SftpError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => t!("нет такого файла или папки"),
            StatusCode::PermissionDenied => t!("нет прав"),
            StatusCode::Eof => t!("файл закончился раньше времени"),
            StatusCode::BadMessage => t!("сервер не понял запрос"),
            StatusCode::NoConnection | StatusCode::ConnectionLost => {
                t!("соединение с сервером потеряно")
            }
            StatusCode::OpUnsupported => t!("сервер не поддерживает это действие"),
            StatusCode::Ok | StatusCode::Failure => t!("сервер не смог это выполнить"),
        },
        SftpError::Timeout => t!("сервер не ответил"),
        SftpError::Limited(_) => t!("превышен предел сервера"),
        SftpError::IO(_) => t!("обмен с сервером прервался"),
        SftpError::UnexpectedPacket | SftpError::UnexpectedBehavior(_) => {
            t!("сервер прислал неожиданный ответ")
        }
    }
}

fn is_status(error: &SftpError, code: StatusCode) -> bool {
    matches!(error, SftpError::Status(status) if status.status_code == code)
}

impl Sftp {
    pub(crate) fn new(core: Arc<SftpCore>, session: Session) -> Self {
        Self { core, session }
    }

    fn raw(&self) -> &SftpSession {
        &self.core.sftp
    }

    fn error(&self, error: SftpError, path: &str) -> SshError {
        let text = sftp_text(&error);
        let known = [StatusCode::NoSuchFile, StatusCode::PermissionDenied];
        if !known.into_iter().any(|code| is_status(&error, code)) {
            self.session.inner.life.original(format!("{path}: {error}"));
        }
        match error {
            SftpError::Status(status) => match status.status_code {
                StatusCode::NoSuchFile => SshError::NotFound(path.to_string()),
                StatusCode::PermissionDenied => SshError::PermissionDenied(path.to_string()),
                _ => SshError::Sftp(format!("{path}: {text}")),
            },
            SftpError::Timeout => SshError::Sftp(text.into()),
            _ => {
                self.core.broken.store(true, Ordering::Relaxed);
                match self.session.check_alive() {
                    Err(lost) => lost,
                    Ok(()) => SshError::Sftp(text.into()),
                }
            }
        }
    }

    fn io_error(&self, error: std::io::Error, path: &str) -> SshError {
        match self.session.check_alive() {
            Err(lost) => lost,
            Ok(()) => {
                self.session.inner.life.original(format!("{path}: {error}"));
                SshError::Sftp(t!("{path}: чтение или запись прервались", path = path))
            }
        }
    }

    fn task<T, F>(&self, work: impl FnOnce(Sftp) -> F + Send + 'static) -> Task<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, SshError>> + Send + 'static,
    {
        Task::spawn(work(self.clone()))
    }

    /// The folder SFTP starts in, normally the user's home.
    pub fn home(&self) -> Task<String> {
        self.canonicalize(".")
    }

    /// Resolve a user-selected destination before planning any writes.
    pub fn canonicalize(&self, path: impl Into<String>) -> Task<String> {
        let path = path.into();
        self.task(move |sftp| async move {
            let real = sftp.raw().canonicalize(path.as_str()).await;
            Ok(real.map_err(|error| sftp.error(error, &path))?.to_string())
        })
    }

    /// Folders first (including symlinks to folders), then by name.
    pub fn list(&self, path: impl Into<String>) -> Task<Vec<FileEntry>> {
        let path = path.into();
        self.task(|sftp| async move { sftp.list_now(&path).await })
    }

    async fn list_now(&self, dir: &str) -> Result<Vec<FileEntry>, SshError> {
        let listing = self.raw().read_dir(dir).await;
        let mut entries: Vec<FileEntry> = listing
            .map_err(|error| self.error(error, dir))?
            .map(|entry| {
                let name = entry.file_name().to_string();
                let path = join(dir, &name);
                FileEntry::new(name, path, &entry.metadata())
            })
            .collect();

        // Where symlinks lead, asked in parallel: a folder may hold hundreds.
        let links: Vec<usize> = (0..entries.len())
            .filter(|at| entries[*at].kind == FileKind::Symlink)
            .collect();
        for batch in links.chunks(32) {
            let mut lookups = JoinSet::new();
            for at in batch.iter().copied() {
                let core = self.core.clone();
                let path = entries[at].path.clone();
                lookups.spawn(async move { (at, core.sftp.metadata(path).await) });
            }
            while let Some(Ok((at, target))) = lookups.join_next().await {
                // A dangling link has no target; it stays a plain symlink.
                entries[at].target_is_dir = target.is_ok_and(|attrs| attrs.is_dir());
            }
        }

        entries.sort_by_cached_key(|entry| {
            (
                !entry.opens_as_dir(),
                entry.name.to_lowercase(),
                entry.name.clone(),
            )
        });
        Ok(entries)
    }

    /// Does not follow a symlink at the end of the path.
    pub fn stat(&self, path: impl Into<String>) -> Task<FileEntry> {
        let path = path.into();
        self.task(|sftp| async move {
            let attrs = sftp.raw().symlink_metadata(path.as_str()).await;
            let attrs = attrs.map_err(|error| sftp.error(error, &path))?;
            let mut entry = FileEntry::new(split(&path).1.to_string(), path.clone(), &attrs);
            if entry.kind == FileKind::Symlink {
                let target = sftp.raw().metadata(path.as_str()).await;
                entry.target_is_dir = target.is_ok_and(|attrs| attrs.is_dir());
            }
            Ok(entry)
        })
    }

    /// The rights of what is at `path`; a symlink is followed.
    pub fn access(&self, path: impl Into<String>) -> Task<FileAccess> {
        let path = path.into();
        self.task(|sftp| async move {
            let attrs = sftp.raw().metadata(path.as_str()).await;
            let attrs = attrs.map_err(|error| sftp.error(error, &path))?;
            let Some(mode) = attrs.permissions else {
                return Err(SshError::Sftp(t!(
                    "{path}: сервер не сообщил права",
                    path = path
                )));
            };
            Ok(FileAccess {
                mode: mode & 0o7777,
                dir: attrs.is_dir(),
                uid: attrs.uid,
                gid: attrs.gid,
            })
        })
    }

    /// Changes the rights of `path` and nothing inside it. A symlink is
    /// followed.
    pub fn set_mode(&self, path: impl Into<String>, mode: u32) -> Task<()> {
        let path = path.into();
        self.task(move |sftp| async move {
            let attrs = FileAttributes {
                permissions: Some(mode & 0o7777),
                ..FileAttributes::empty()
            };
            let set = sftp.raw().set_metadata(path.as_str(), attrs).await;
            set.map_err(|error| sftp.error(error, &path))
        })
    }

    /// The names of the owner and the group, when the server tells them. SFTP
    /// itself knows only their numbers.
    pub fn owner_names(&self, access: &FileAccess) -> Task<(Option<String>, Option<String>)> {
        let (uid, gid) = (access.uid, access.gid);
        self.task(move |sftp| async move {
            let ask = |table: &str, id: Option<u32>| {
                let options = ExecOptions {
                    timeout: Duration::from_secs(10),
                    max_output: 64 * 1024,
                    ..ExecOptions::default()
                };
                let command = id.map(|id| format!("getent {table} {id}"));
                command.map(|command| sftp.session.exec(command, options))
            };
            let (users, groups) = (ask("passwd", uid), ask("group", gid));
            let mut names = [None, None];
            for (at, (answer, id)) in [(users, uid), (groups, gid)].into_iter().enumerate() {
                if let Some(answer) = answer
                    && let Ok(answer) = answer.await
                {
                    names[at] = named(&String::from_utf8_lossy(&answer.stdout), id);
                }
            }
            let [owner, group] = names;
            Ok((owner, group))
        })
    }

    pub fn read_link(&self, path: impl Into<String>) -> Task<String> {
        let path = path.into();
        self.task(|sftp| async move {
            let target = sftp.raw().read_link(path.as_str()).await;
            Ok(target
                .map_err(|error| sftp.error(error, &path))?
                .to_string())
        })
    }

    /// Reads what was added to a file after `from`, at most the last `most`
    /// bytes. The part starts elsewhere than at `from` when more was added, or
    /// when the file is shorter now and so another one.
    pub fn read_tail(
        &self,
        path: impl Into<String>,
        from: Option<u64>,
        most: u64,
    ) -> Task<FilePart> {
        let path = path.into();
        self.task(move |sftp| async move {
            let attrs = sftp.raw().metadata(path.as_str()).await;
            let attrs = attrs.map_err(|error| sftp.error(error, &path))?;
            if attrs.is_dir() {
                return Err(SshError::Sftp(t!("{path}: это папка", path = path)));
            }
            let size = attrs.size.unwrap_or(0);
            let last = size.saturating_sub(most);
            let start = match from {
                Some(from) if from <= size => from.max(last),
                _ => last,
            };
            let mut part = FilePart {
                start,
                data: Vec::new(),
                size,
            };
            if start == size {
                return Ok(part);
            }
            let file = sftp.raw().open(path.as_str()).await;
            let mut file = file.map_err(|error| sftp.error(error, &path))?;
            let read = async {
                file.seek(SeekFrom::Start(start)).await?;
                file.take(size - start).read_to_end(&mut part.data).await
            };
            read.await.map_err(|error| sftp.io_error(error, &path))?;
            Ok(part)
        })
    }

    /// Reads a whole file into memory, refusing anything over `max_size`.
    pub fn read_file(&self, path: impl Into<String>, max_size: u64) -> Task<Vec<u8>> {
        let path = path.into();
        self.task(move |sftp| async move {
            let attrs = sftp.raw().metadata(path.as_str()).await;
            let size = attrs
                .map_err(|error| sftp.error(error, &path))?
                .size
                .unwrap_or(0);
            let too_large = |size| SshError::TooLarge {
                size,
                limit: max_size,
            };
            if size > max_size {
                return Err(too_large(size));
            }
            let file = sftp.raw().open(path.as_str()).await;
            let file = file.map_err(|error| sftp.error(error, &path))?;
            let mut data = Vec::with_capacity(size as usize);
            // The size may be stale or missing, so the limit is enforced here too.
            let read = file.take(max_size + 1).read_to_end(&mut data).await;
            read.map_err(|error| sftp.io_error(error, &path))?;
            match data.len() as u64 > max_size {
                true => Err(too_large(data.len() as u64)),
                false => Ok(data),
            }
        })
    }

    /// Replaces the file's contents safely: the new contents go to a temporary
    /// file that is renamed over the old one, so a lost connection leaves the
    /// old file whole. Permissions and owner are kept.
    ///
    /// Fails with [`SshError::WouldOverwriteInPlace`], writing nothing, when
    /// that is impossible: no right to create files in the folder, or to keep
    /// the file's owner. Ask the user, then use [`Sftp::write_file_in_place`].
    pub fn write_file(&self, path: impl Into<String>, data: Vec<u8>) -> Task<()> {
        self.write(path.into(), data, false)
    }

    /// Overwrites the file directly. A connection lost midway leaves it cut
    /// short, so use this only after [`Sftp::write_file`] refused.
    pub fn write_file_in_place(&self, path: impl Into<String>, data: Vec<u8>) -> Task<()> {
        self.write(path.into(), data, true)
    }

    fn write(&self, path: String, data: Vec<u8>, in_place: bool) -> Task<()> {
        self.task(move |sftp| async move {
            let total = data.len() as u64;
            let stored = sftp.store(
                &path,
                data.as_slice(),
                total,
                None,
                if in_place {
                    WriteMode::EditInPlace
                } else {
                    WriteMode::Edit
                },
            );
            stored.await.map(drop)
        })
    }

    /// Sends a local file. The remote file appears under its name only when
    /// complete. Like [`Sftp::write_file`], it fails with
    /// [`SshError::WouldOverwriteInPlace`] when an existing file cannot be
    /// replaced safely.
    pub fn upload(&self, local: impl Into<PathBuf>, remote: impl Into<String>) -> Transfer {
        self.send(local.into(), remote.into(), WriteMode::Replace)
    }

    /// Sends a local file straight over the remote one. See
    /// [`Sftp::write_file_in_place`] for the risk.
    pub fn upload_in_place(
        &self,
        local: impl Into<PathBuf>,
        remote: impl Into<String>,
    ) -> Transfer {
        self.send(local.into(), remote.into(), WriteMode::InPlace)
    }

    /// Publishes only under a free name, even if another writer finishes first.
    pub fn upload_new(&self, local: impl Into<PathBuf>, remote: impl Into<String>) -> Transfer {
        self.send(local.into(), remote.into(), WriteMode::New)
    }

    fn send(&self, local: PathBuf, remote: String, mode: WriteMode) -> Transfer {
        let sftp = self.clone();
        Transfer::start(move |progress| async move {
            let file = tokio::fs::File::open(&local)
                .await
                .map_err(SshError::local)?;
            let total = file.metadata().await.map_err(SshError::local)?.len();
            sftp.store(&remote, file, total, Some((&local, progress)), mode)
                .await
        })
    }

    /// Fetches a file. It is written next to `local` under a temporary name
    /// and renamed when complete; a cancelled download leaves nothing behind.
    pub fn download(&self, remote: impl Into<String>, local: impl Into<PathBuf>) -> Transfer {
        self.receive(remote.into(), local.into(), true)
    }

    /// Downloads without overwriting a name claimed during the transfer.
    pub fn download_new(&self, remote: impl Into<String>, local: impl Into<PathBuf>) -> Transfer {
        self.receive(remote.into(), local.into(), false)
    }

    fn receive(&self, remote: String, local: PathBuf, replace: bool) -> Transfer {
        let sftp = self.clone();
        Transfer::start(move |progress| async move {
            sftp.fetch(&remote, &local, progress, replace).await
        })
    }

    pub fn create_dir(&self, path: impl Into<String>) -> Task<()> {
        let path = path.into();
        self.task(|sftp| async move {
            let made = sftp.raw().create_dir(path.as_str()).await;
            made.map_err(|error| sftp.error(error, &path))
        })
    }

    /// Creates an empty file. Fails when something with this name exists.
    pub fn create_file(&self, path: impl Into<String>) -> Task<()> {
        let path = path.into();
        self.task(|sftp| async move {
            let flags = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
            let file = sftp.raw().open_with_flags(path.as_str(), flags).await;
            let file = file.map_err(|error| sftp.error(error, &path))?;
            file.close()
                .await
                .map_err(|error| sftp.io_error(error, &path))
        })
    }

    /// Fails when the new name is taken.
    pub fn rename(&self, from: impl Into<String>, to: impl Into<String>) -> Task<()> {
        let (from, to) = (from.into(), to.into());
        self.task(|sftp| async move {
            let renamed = sftp.raw().rename(from.as_str(), to.as_str()).await;
            renamed.map_err(|error| sftp.error(error, &from))
        })
    }

    pub fn remove_file(&self, path: impl Into<String>) -> Task<()> {
        let path = path.into();
        self.task(|sftp| async move {
            let removed = sftp.raw().remove_file(path.as_str()).await;
            removed.map_err(|error| sftp.error(error, &path))
        })
    }

    /// With `recursive`, removes everything inside first. Symlinks are
    /// removed as links: what they point to is never touched.
    pub fn remove_dir(&self, path: impl Into<String>, recursive: bool) -> Task<()> {
        let path = path.into();
        self.task(move |sftp| async move {
            match recursive {
                true => sftp.remove_tree(&path).await,
                false => {
                    let removed = sftp.raw().remove_dir(path.as_str()).await;
                    removed.map_err(|error| sftp.error(error, &path))
                }
            }
        })
    }

    async fn is_real_dir(&self, path: &str) -> Result<bool, SshError> {
        let attrs = self.raw().symlink_metadata(path).await;
        Ok(attrs.map_err(|error| self.error(error, path))?.is_dir())
    }

    async fn remove_tree(&self, root: &str) -> Result<(), SshError> {
        if !self.is_real_dir(root).await? {
            let removed = self.raw().remove_file(root).await;
            return removed.map_err(|error| self.error(error, root));
        }
        let mut stack = vec![(root.to_string(), false)];
        while let Some((dir, emptied)) = stack.pop() {
            if emptied {
                let removed = self.raw().remove_dir(dir.as_str()).await;
                removed.map_err(|error| self.error(error, &dir))?;
                continue;
            }
            let listing = self.raw().read_dir(dir.as_str()).await;
            let listing = listing.map_err(|error| self.error(error, &dir))?;
            stack.push((dir.clone(), true));
            for entry in listing {
                let path = join(&dir, &entry.file_name().to_string());
                // A listing may describe what a link points to. Ask again
                // without following links before going inside.
                if entry.file_type().is_dir() && self.is_real_dir(&path).await? {
                    stack.push((path, false));
                } else {
                    let removed = self.raw().remove_file(path.as_str()).await;
                    removed.map_err(|error| self.error(error, &path))?;
                }
            }
        }
        Ok(())
    }

    /// Writes `source` to `path`: through a temporary file, or directly when
    /// `in_place` is set.
    async fn store(
        &self,
        path: &str,
        mut source: impl AsyncRead + Unpin,
        total: u64,
        upload: Option<(&Path, Progress)>,
        mode: WriteMode,
    ) -> Result<u64, SshError> {
        let raw = self.raw();
        // A symlink must keep pointing at its file: write to the file itself.
        let link = raw
            .symlink_metadata(path)
            .await
            .is_ok_and(|attrs| attrs.is_symlink());
        if link && !matches!(mode, WriteMode::Edit | WriteMode::EditInPlace) {
            return Err(SshError::Sftp(t!("Нельзя записать файл по ссылке").into()));
        }
        let in_place = matches!(mode, WriteMode::InPlace | WriteMode::EditInPlace);
        let target = match link {
            true => {
                let real = raw.canonicalize(path).await;
                real.map_err(|error| self.error(error, path))?.to_string()
            }
            false => path.to_string(),
        };
        let old = raw.metadata(target.as_str()).await.ok();
        if mode == WriteMode::New && old.is_some() {
            return Err(SshError::Sftp(t!("Такое имя уже есть в этой папке").into()));
        }
        if old.as_ref().is_some_and(|attrs| attrs.is_dir()) {
            return Err(SshError::Sftp(t!("{target}: это папка", target = target)));
        }

        let (dir, name) = split(&target);
        let tag = &crate::model::new_id()[..8];
        let temp = join(dir, &format!(".{name}.boxfish-{tag}.tmp"));
        let flags = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
        let unsafe_to_replace = || SshError::WouldOverwriteInPlace(target.clone());
        let (mut file, guard) = if in_place {
            (self.open_in_place(&target).await?, None)
        } else {
            match raw.open_with_flags(temp.as_str(), flags).await {
                Ok(file) => {
                    let guard = TempFile::new(self.core.clone(), temp.clone());
                    if !self.adopt(&temp, old.as_ref()).await {
                        // Dropping the guard removes the temporary file.
                        return Err(unsafe_to_replace());
                    }
                    (file, Some(guard))
                }
                // No right to create files here, yet the file itself may be writable.
                Err(error) if old.is_some() && is_status(&error, StatusCode::PermissionDenied) => {
                    return Err(unsafe_to_replace());
                }
                Err(error) => return Err(self.error(error, &target)),
            }
        };

        let mut buffer = vec![0; CHUNK];
        let mut done = 0;
        loop {
            let read = source.read(&mut buffer).await.map_err(SshError::local)?;
            if read == 0 {
                break;
            }
            let written = file.write_all(&buffer[..read]).await;
            written.map_err(|error| self.io_error(error, &target))?;
            done += read as u64;
            if let Some((_, progress)) = &upload {
                progress.report(done, total);
            }
        }
        let _ = file.sync_all().await;
        file.close()
            .await
            .map_err(|error| self.io_error(error, &target))?;

        // An open descriptor can still serve cached bytes after the drive
        // disappears. Never publish an incomplete or orphaned upload.
        if let Some((local, _)) = upload {
            if done < total {
                return Err(SshError::local(std::io::ErrorKind::UnexpectedEof.into()));
            }
            tokio::fs::metadata(local).await.map_err(SshError::local)?;
        }
        if let Some(guard) = guard {
            self.put_in_place(&temp, &target, old.is_some()).await?;
            guard.keep();
        }
        Ok(done)
    }

    async fn open_in_place(&self, target: &str) -> Result<File, SshError> {
        let flags = OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE;
        let file = self.raw().open_with_flags(target, flags).await;
        file.map_err(|error| self.error(error, target))
    }

    /// Gives the temporary file the old file's permissions and owner.
    /// `false` means the owner cannot be kept, so replacing the file by a
    /// rename would silently change who owns it.
    async fn adopt(&self, temp: &str, old: Option<&Metadata>) -> bool {
        let Some(old) = old else {
            return true;
        };
        let raw = self.raw();
        if let Some(mode) = old.permissions {
            let attrs = FileAttributes {
                permissions: Some(mode & 0o7777),
                ..FileAttributes::empty()
            };
            let _ = raw.set_metadata(temp, attrs).await;
        }
        let Ok(new) = raw.metadata(temp).await else {
            return true;
        };
        let same = |ours: Option<u32>, theirs: Option<u32>| theirs.is_none() || ours == theirs;
        if same(new.uid, old.uid) && same(new.gid, old.gid) {
            return true;
        }
        let attrs = FileAttributes {
            uid: old.uid.or(new.uid),
            gid: old.gid.or(new.gid),
            ..FileAttributes::empty()
        };
        raw.set_metadata(temp, attrs).await.is_ok()
    }

    /// Renames the finished temporary file over the target.
    async fn put_in_place(&self, temp: &str, target: &str, replaces: bool) -> Result<(), SshError> {
        let raw = self.raw();
        if !replaces {
            let Err(error) = raw.rename(temp, target).await else {
                return Ok(());
            };
            // The name was free when the upload began. Say what happened only
            // when something is there now.
            let found = raw.symlink_metadata(target).await;
            return Err(match found {
                Ok(attrs) if !attrs.is_dir() => SshError::Appeared(split(target).1.to_string()),
                _ => self.error(error, target),
            });
        }
        // The OpenSSH extension replaces the target in one step.
        match raw.posix_rename(temp, target).await {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(error) => return Err(self.error(error, target)),
        }
        // Plain SFTP cannot rename over a file. Move the old one aside first,
        // so at every moment either it or the new one is whole.
        let aside = format!("{temp}.old");
        let moved = raw.rename(target, aside.as_str()).await;
        moved.map_err(|error| self.error(error, target))?;
        if let Err(error) = raw.rename(temp, target).await {
            let _ = raw.rename(aside.as_str(), target).await;
            return Err(self.error(error, target));
        }
        let _ = raw.remove_file(aside.as_str()).await;
        Ok(())
    }

    async fn fetch(
        &self,
        remote: &str,
        local: &Path,
        progress: Progress,
        replace: bool,
    ) -> Result<u64, SshError> {
        let raw = self.raw();
        let attrs = raw.metadata(remote).await;
        let attrs = attrs.map_err(|error| self.error(error, remote))?;
        if attrs.is_dir() {
            return Err(SshError::Sftp(t!("{remote}: это папка", remote = remote)));
        }
        let total = attrs.size.unwrap_or(0);
        let mut file = raw
            .open(remote)
            .await
            .map_err(|error| self.error(error, remote))?;

        let parent = local.parent().unwrap_or(Path::new(".")).to_owned();
        let temp = tokio::task::spawn_blocking(move || {
            let builder = tempfile::Builder::new();
            #[cfg(unix)]
            let builder = {
                use std::os::unix::fs::PermissionsExt;
                // Like File::create, let the process umask set the final mode.
                let mut builder = builder;
                builder.permissions(std::fs::Permissions::from_mode(0o666));
                builder
            };
            builder.tempfile_in(parent)
        })
        .await
        .map_err(|_| SshError::Cancelled)?
        .map_err(SshError::local)?;
        let (out, part) = temp.into_parts();
        let mut out = tokio::fs::File::from_std(out);

        let mut buffer = vec![0; CHUNK];
        let mut done = 0;
        loop {
            let read = file.read(&mut buffer).await;
            let read = read.map_err(|error| self.io_error(error, remote))?;
            if read == 0 {
                break;
            }
            out.write_all(&buffer[..read])
                .await
                .map_err(SshError::local)?;
            done += read as u64;
            progress.report(done, total);
        }
        out.flush().await.map_err(SshError::local)?;
        out.sync_all().await.map_err(SshError::local)?;
        drop(out);
        if attrs.size.is_some_and(|size| done < size) {
            return Err(SshError::Sftp(
                t!("Размер файла изменился. Скачай его ещё раз").into(),
            ));
        }
        // Do not leave a detached rename running after a cancellation.
        let published = if replace {
            replace_file(part, local)
        } else {
            #[cfg(target_os = "macos")]
            {
                crate::exclusive::persist_new(part, local)
            }
            #[cfg(not(target_os = "macos"))]
            {
                part.persist_noclobber(local).map_err(|error| error.error)
            }
        };
        published.map_err(|error| {
            let taken = !replace && error.kind() == std::io::ErrorKind::AlreadyExists;
            match local.file_name() {
                Some(name) if taken && !local.is_dir() => {
                    SshError::Appeared(name.to_string_lossy().into_owned())
                }
                _ => SshError::local(error),
            }
        })?;
        Ok(done)
    }
}

/// Puts the finished temporary file over `to`. When that fails the temporary
/// file is removed and the old one stays whole.
#[cfg(not(windows))]
fn replace_file(part: tempfile::TempPath, to: &Path) -> std::io::Result<()> {
    part.persist(to).map_err(|error| error.error)
}

/// `persist` uses MoveFileExW, which refuses a file another program is reading.
/// The rename of the standard library does not.
#[cfg(windows)]
fn replace_file(mut part: tempfile::TempPath, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, SetFileAttributesW};

    // The verbatim form also takes a path longer than 260 characters.
    let wide: Vec<u16> = part
        .canonicalize()?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    // `persist` would have taken off the temporary mark of tempfile.
    // SAFETY: the path is NUL terminated and lives through the call.
    if unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_NORMAL) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    std::fs::rename(&part, to)?;
    part.disable_cleanup(true);
    Ok(())
}

#[cfg(all(test, windows))]
mod replace_tests {
    use super::replace_file;
    use std::io::{Read as _, Write as _};
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::path::Path;

    const TEMPORARY: u32 = 0x100;
    const SHARE_READ: u32 = 1;

    fn part(dir: &Path) -> tempfile::TempPath {
        let mut part = tempfile::NamedTempFile::new_in(dir).unwrap();
        part.write_all(b"new").unwrap();
        let part = part.into_temp_path();
        let attributes = std::fs::metadata(&part).unwrap().file_attributes();
        assert_ne!(attributes & TEMPORARY, 0);
        part
    }

    #[test]
    fn replaces_a_file_somebody_is_reading() {
        let dir = tempfile::tempdir().unwrap();
        let to = dir.path().join("file");
        std::fs::write(&to, b"old").unwrap();
        let mut reader = std::fs::File::open(&to).unwrap();
        replace_file(part(dir.path()), &to).unwrap();
        let mut old = String::new();
        reader.read_to_string(&mut old).unwrap();
        assert_eq!(old, "old");
        assert_eq!(std::fs::read(&to).unwrap(), b"new");
        let attributes = std::fs::metadata(&to).unwrap().file_attributes();
        assert_eq!(attributes & TEMPORARY, 0);
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn a_refusal_keeps_the_old_file_and_no_temporary_one() {
        let dir = tempfile::tempdir().unwrap();
        let to = dir.path().join("file");
        std::fs::write(&to, b"old").unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ)
            .open(&to)
            .unwrap();
        assert!(replace_file(part(dir.path()), &to).is_err());
        drop(held);
        assert_eq!(std::fs::read(&to).unwrap(), b"old");
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }
}

/// Removes the remote temporary file unless the write completed.
struct TempFile {
    core: Arc<SftpCore>,
    path: Option<String>,
}

impl TempFile {
    fn new(core: Arc<SftpCore>, path: String) -> Self {
        Self {
            core,
            path: Some(path),
        }
    }

    fn keep(mut self) {
        self.path = None;
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let core = self.core.clone();
            runtime().spawn(async move {
                let _ = core.sftp.remove_file(path).await;
            });
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferEvent {
    Progress {
        done: u64,
        total: u64,
    },
    /// Last event on success.
    Finished {
        bytes: u64,
    },
    /// Last event on failure or cancellation.
    Failed(SshError),
}

pub(crate) struct Progress {
    events: mpsc::Sender<TransferEvent>,
    last: std::sync::Mutex<Instant>,
}

impl Progress {
    /// Skips reports that come too often or that nobody has read yet.
    fn report(&self, done: u64, total: u64) {
        let mut last = self.last.lock().unwrap();
        if done == total || last.elapsed() >= Duration::from_millis(50) {
            *last = Instant::now();
            let _ = self
                .events
                .try_send(TransferEvent::Progress { done, total });
        }
    }
}

/// A running upload or download. It keeps going when dropped; call
/// [`Transfer::cancel`] to stop it.
pub struct Transfer {
    pub events: Events<TransferEvent>,
    cancel: Arc<Notify>,
}

impl Transfer {
    fn start<F>(work: impl FnOnce(Progress) -> F + Send + 'static) -> Self
    where
        F: Future<Output = Result<u64, SshError>> + Send + 'static,
    {
        let (events_tx, events_rx) = mpsc::channel(16);
        let cancel = Arc::new(Notify::new());
        let cancelled = cancel.clone();
        let progress = Progress {
            events: events_tx.clone(),
            last: std::sync::Mutex::new(Instant::now()),
        };
        runtime().spawn(async move {
            // Dropping the work on cancel runs its clean-up of partial files.
            let result = tokio::select! {
                result = work(progress) => result,
                _ = cancelled.notified() => Err(SshError::Cancelled),
            };
            let event = match result {
                Ok(bytes) => TransferEvent::Finished { bytes },
                Err(error) => TransferEvent::Failed(error),
            };
            let _ = events_tx.send(event).await;
        });
        Self {
            events: Events::bounded(events_rx),
            cancel,
        }
    }

    pub fn cancel(&self) {
        self.cancel.notify_one();
    }

    /// Blocks until the transfer ends and returns the number of bytes moved.
    /// Must not be called from a tokio runtime.
    pub fn wait(mut self) -> Result<u64, SshError> {
        loop {
            match self.events.recv_blocking() {
                Some(TransferEvent::Finished { bytes }) => return Ok(bytes),
                Some(TransferEvent::Failed(error)) => return Err(error),
                Some(TransferEvent::Progress { .. }) => {}
                None => return Err(SshError::Cancelled),
            }
        }
    }
}
