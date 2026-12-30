//! What holds the claim on a Mac, and the way to the Boxfish that has it.
//!
//! The claim is a lock on a file in the folder of data. The system lets it go
//! with the process, however that ends, and the file itself means nothing.
//! The question goes through a socket in the folder macOS keeps for each user,
//! which nobody else can enter; both sides also check whom they talk to.

use super::{Answer, Claim, patience, settle};
use std::{
    ffi::{CStr, OsStr},
    fs::{self, File, OpenOptions, Permissions, TryLockError},
    io::{self, Read as _, Write as _},
    os::{
        fd::AsRawFd as _,
        unix::{
            ffi::OsStrExt as _,
            fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    time::Duration,
};

/// The file in the folder of data that is locked. It stays there, empty.
const LOCK: &str = "boxfish.lock";

/// How long one question waits for its answer.
const ANSWER: Duration = Duration::from_secs(3);

/// How long the first one waits for a start to say that it is ready.
const READY: Duration = Duration::from_secs(1);

fn user() -> libc::uid_t {
    // SAFETY: always succeeds and touches no memory.
    unsafe { libc::geteuid() }
}

/// Held for as long as a Boxfish runs. Empty when the folder of data cannot
/// be locked: such trouble must not keep the person from their program.
#[derive(Default)]
pub struct Only(Option<File>);

impl Only {
    /// `None` when another process holds the folder.
    fn take(dir: &Path) -> Option<Self> {
        let file = match open_lock(dir) {
            Ok(file) => file,
            Err(error) => {
                eprintln!("boxfish: no lock in the data folder: {error}");
                return Some(Self(None));
            }
        };
        match file.try_lock() {
            Ok(()) => Some(Self(Some(file))),
            Err(TryLockError::WouldBlock) => None,
            Err(TryLockError::Error(error)) => {
                eprintln!("boxfish: the data folder cannot be locked: {error}");
                Some(Self(None))
            }
        }
    }

    /// Hands every question of a later start to `asked`, on another thread.
    pub fn listen(&self, asked: impl Fn(Asked) + Send + 'static) -> io::Result<()> {
        let Some(file) = &self.0 else {
            return Ok(());
        };
        let path = socket(&file.metadata()?)?;
        // Left by the one before. Nobody else is there: this one has the lock.
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, Permissions::from_mode(0o600))?;
        std::thread::Builder::new()
            .name("second starts".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    match stream {
                        Ok(stream) => {
                            if ready(&stream) {
                                asked(Asked(stream));
                            }
                        }
                        // Out of files, for one: not worth a busy loop.
                        Err(_) => std::thread::sleep(Duration::from_millis(100)),
                    }
                }
            })?;
        Ok(())
    }
}

impl Drop for Only {
    fn drop(&mut self) {
        // Before the lock goes: after it the socket may be of the next one.
        if let Some(file) = &self.0
            && let Ok(path) = file.metadata().and_then(|lock| socket(&lock))
        {
            let _ = fs::remove_file(path);
        }
    }
}

/// A later start that waits for an answer. Dropped without one, it asks again.
pub struct Asked(UnixStream);

impl Asked {
    /// The window is in front of the person: the one that asks may leave.
    pub fn came(mut self) {
        // It may have run out of patience already.
        let _ = self.0.write_all(&[1]);
    }
}

fn open_lock(dir: &Path) -> io::Result<File> {
    fs::create_dir_all(dir)?;
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        // Another user who could open it could also hold the lock.
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(LOCK))?;
    let about = file.metadata()?;
    match about.is_file() && about.uid() == user() {
        true => Ok(file),
        false => Err(io::Error::other("the lock file is not ours")),
    }
}

/// Where the holder of this lock file listens. Named after the file itself,
/// so that every way to write the folder leads to one place. A path inside
/// the folder of data could be longer than a socket may have.
fn socket(lock: &fs::Metadata) -> io::Result<PathBuf> {
    let mut buffer = [0u8; libc::PATH_MAX as usize];
    // SAFETY: the buffer is as long as said.
    let size = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_CACHE_DIR,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if size == 0 || size > buffer.len() {
        return Err(io::Error::last_os_error());
    }
    let folder = CStr::from_bytes_until_nul(&buffer).map_err(io::Error::other)?;
    let name = format!("boxfish-{:x}-{:x}.sock", lock.dev(), lock.ino());
    Ok(Path::new(OsStr::from_bytes(folder.to_bytes())).join(name))
}

fn same_user(stream: &UnixStream) -> bool {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: an open socket and two places to write to.
    let read = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) };
    read == 0 && uid == user()
}

/// Whether this is a start of the same user that waits for an answer.
fn ready(mut stream: &UnixStream) -> bool {
    same_user(stream)
        && stream.set_read_timeout(Some(READY)).is_ok()
        && stream.read_exact(&mut [0]).is_ok()
}

/// Asks the holder of the folder to bring its window forward.
fn ask(dir: &Path) -> Answer {
    let path = fs::symlink_metadata(dir.join(LOCK)).and_then(|lock| socket(&lock));
    let Ok(mut stream) = path.and_then(UnixStream::connect) else {
        return Answer::NotThere;
    };
    let mut answer = [0];
    let heard = same_user(&stream)
        && stream.set_read_timeout(Some(ANSWER)).is_ok()
        // Only now: macOS refuses the calls above once the other side has
        // answered and hung up, and the answer would be lost.
        && stream.write_all(&[1]).is_ok()
        && stream.read_exact(&mut answer).is_ok();
    match heard && answer == [1] {
        true => Answer::Came,
        false => Answer::Silent,
    }
}

/// Finds out whether this start is the only one with the data in `dir`, and
/// brings the other one forward when it is not.
pub fn claim(dir: &Path) -> Claim<Only> {
    settle(|| Only::take(dir), || ask(dir), patience())
}
