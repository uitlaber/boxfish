//! What files on servers held before they were changed here, so that a bad
//! edit can be undone. Contents are bytes from end to end: the encoding of
//! the text does not matter. Windows and macOS encrypt them for the current
//! user; elsewhere only the file permissions protect them.
//!
//! The name of a file says what is in it: `<time>-<size>.bin`, on macOS
//! `.enc` for an encrypted one. There `.bin` is what was kept before Boxfish
//! could encrypt on macOS; such files stay until their time is up or until
//! the person has them encrypted or deleted. `.part` is an encrypted file not
//! finished yet.

use crate::seal::{ENCRYPTS, NoKey, Sealer};
use data_encoding::HEXLOWER;
use ring::digest;
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

const DIR: &str = "file-versions";
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
pub const KEEP_DAYS: u64 = 30;
/// All versions of all files together, bytes.
const MAX_TOTAL: u64 = 500 * 1024 * 1024;
const MAC: bool = cfg!(target_os = "macos");
/// The ending of the versions written now.
const KEPT: &str = if MAC { "enc" } else { "bin" };
const UNFINISHED: &str = "part";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Versions {
    root: PathBuf,
    server: String,
    sealer: Sealer,
    /// Whether new versions are written; old ones can be read either way.
    pub on: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// When the file was about to be changed.
    pub time_ms: u64,
    pub size: u64,
    file: PathBuf,
    sealed: bool,
    sealer: Sealer,
}

impl Version {
    pub fn read(&self) -> io::Result<Vec<u8>> {
        let data = fs::read(&self.file)?;
        if !self.sealed {
            return Ok(data);
        }
        self.sealer.unseal(&data)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, t!("версия не расшифровалась"))
        })
    }
}

impl Versions {
    /// `server` tells servers apart; it is not written anywhere.
    pub fn new(data_dir: &Path, server: &str, on: bool) -> Self {
        Self {
            root: data_dir.join(DIR),
            server: server.into(),
            sealer: Sealer::for_dir(data_dir),
            on,
        }
    }

    fn dir_of(&self, path: &str) -> PathBuf {
        let name = format!("{}\0{path}", self.server);
        let hash = digest::digest(&digest::SHA256, name.as_bytes());
        self.root.join(HEXLOWER.encode(&hash.as_ref()[..16]))
    }

    /// Versions of one file, the latest first.
    pub fn list(&self, path: &str) -> Vec<Version> {
        let mut found = versions_in(&self.dir_of(path), &self.sealer);
        if MAC {
            // Both are there when encrypting was cut short at the very end.
            let plain: Vec<_> = found.iter().filter(|v| !v.sealed).cloned().collect();
            found.retain(|v| !v.sealed || !plain.iter().any(|p| p.same_name(v)));
        }
        found.sort_by_key(|version| std::cmp::Reverse(version.time_ms));
        found
    }

    /// Keeps `data` as what `path` held until now. Repeating the latest
    /// version, as a retried save does, adds nothing.
    pub fn keep(&self, path: &str, data: &[u8], now_ms: u64) -> io::Result<()> {
        let latest = self.list(path).into_iter().next();
        if let Some(latest) = &latest
            && latest.size == data.len() as u64
            && latest.read().is_ok_and(|old| old == data)
        {
            return Ok(());
        }
        // Without a key this ends here, before anything is on the disk.
        let sealed = match ENCRYPTS {
            true => self.sealer.seal(data)?,
            false => data.to_vec(),
        };
        let room = MAX_TOTAL - sealed.len() as u64;
        clean(&self.root, &self.sealer, now_ms, room);
        let dir = self.dir_of(path);
        create_private(&dir)?;
        // Later than the one before even when the clock was moved back.
        let mut time = latest.map_or(now_ms, |latest| now_ms.max(latest.time_ms + 1));
        let (file, mut out) = loop {
            let file = dir.join(name_of(time, data.len() as u64, KEPT));
            match open_new(&file) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => time += 1,
                opened => break (file, opened?),
            }
        };
        let written = out.write_all(&sealed).and_then(|()| out.sync_all());
        if written.is_err() {
            drop(out);
            let _ = fs::remove_file(&file);
        }
        written
    }
}

/// Deletes what is older than a month.
pub fn expire(data_dir: &Path, now_ms: u64) {
    let sealer = Sealer::for_dir(data_dir);
    clean(&data_dir.join(DIR), &sealer, now_ms, MAX_TOTAL);
}

/// How many versions lie here unencrypted although this system can encrypt.
pub fn unencrypted(data_dir: &Path) -> usize {
    plain(&data_dir.join(DIR), &Sealer::for_dir(data_dir)).len()
}

/// What [`encrypt_old`] or [`delete_old`] managed to do.
#[derive(Debug, Default)]
pub struct Moved {
    pub done: usize,
    /// Files left as they were, and why the first of them was.
    pub left: usize,
    pub error: Option<io::Error>,
}

/// Encrypts the versions kept unencrypted. An old file goes only after the
/// new one was read back from the disk and is the same.
pub fn encrypt_old(data_dir: &Path) -> Moved {
    encrypt_all(&data_dir.join(DIR), &Sealer::for_dir(data_dir))
}

/// Deletes the versions kept unencrypted.
pub fn delete_old(data_dir: &Path) -> Moved {
    let _lock = old_files();
    let root = data_dir.join(DIR);
    each(plain(&root, &Sealer::for_dir(data_dir)), |version| {
        version.remove()
    })
}

fn encrypt_all(root: &Path, sealer: &Sealer) -> Moved {
    let _lock = old_files();
    each(plain(root, sealer), |version| {
        let done = version.encrypt(|| Ok(()));
        if done.is_err() {
            let _ = fs::remove_file(version.unfinished());
        }
        done
    })
}

/// One window can be asked twice; the second time waits for the first.
fn old_files() -> MutexGuard<'static, ()> {
    static OLD: Mutex<()> = Mutex::new(());
    OLD.lock().unwrap_or_else(PoisonError::into_inner)
}

fn each(versions: Vec<Version>, mut run: impl FnMut(&Version) -> io::Result<()>) -> Moved {
    let mut moved = Moved::default();
    let all = versions.len();
    for (at, version) in versions.iter().enumerate() {
        match run(version) {
            Ok(()) => moved.done += 1,
            // Its month has ended meanwhile.
            Err(error) if error.kind() == io::ErrorKind::NotFound && !version.file.exists() => {}
            Err(error) => {
                // Without a key the others will not do either.
                let hopeless = error.get_ref().is_some_and(|e| e.is::<NoKey>());
                moved.left += 1;
                moved.error.get_or_insert(error);
                if hopeless {
                    moved.left = all - at;
                    break;
                }
            }
        }
    }
    moved
}

fn plain(root: &Path, sealer: &Sealer) -> Vec<Version> {
    if !MAC {
        return Vec::new();
    }
    let mut found = all_in(root, sealer);
    found.retain(|version| !version.sealed);
    found
}

fn name_of(time: u64, size: u64, ending: &str) -> String {
    format!("{time}-{size}.{ending}")
}

impl Version {
    fn same_name(&self, other: &Self) -> bool {
        (self.time_ms, self.size) == (other.time_ms, other.size)
    }

    /// Where the encrypted file is put together. Another program at the same
    /// work has a name of its own.
    fn unfinished(&self) -> PathBuf {
        let ending = format!("{}.{UNFINISHED}", std::process::id());
        self.file.with_extension(ending)
    }

    fn remove(&self) -> io::Result<()> {
        fs::remove_file(&self.file)?;
        if let Some(dir) = self.file.parent() {
            drop_unfinished(dir);
            // Only goes when nothing is left in it.
            let _ = fs::remove_dir(dir);
        }
        Ok(())
    }

    /// Puts an encrypted file in place of this plain one. `step` runs between
    /// the steps: the tests stop there, as a power cut would.
    fn encrypt(&self, mut step: impl FnMut() -> io::Result<()>) -> io::Result<()> {
        let damaged = || io::Error::from(io::ErrorKind::InvalidData);
        let data = self.read()?;
        let sealed = self.sealer.seal(&data)?;
        let dir = self.file.parent().ok_or_else(damaged)?;
        step()?;
        let mut time = self.time_ms;
        let file = loop {
            let file = dir.join(name_of(time, self.size, KEPT));
            match fs::read(&file) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => break Some(file),
                Err(error) => return Err(error),
                // Cut short last time, right before the old file was to go.
                Ok(there) if self.sealer.unseal(&there)?.as_ref() == Some(&data) => break None,
                Ok(_) => time += 1,
            }
        };
        if let Some(file) = file {
            let part = self.unfinished();
            // Left by a process with the same number, if at all.
            let _ = fs::remove_file(&part);
            let mut out = open_new(&part)?;
            step()?;
            out.write_all(&sealed)?;
            out.sync_all()?;
            drop(out);
            step()?;
            if self.sealer.unseal(&fs::read(&part)?)?.as_ref() != Some(&data) {
                return Err(damaged());
            }
            step()?;
            fs::rename(&part, &file)?;
        }
        // The new name has to be on the disk before the old one goes.
        fs::File::open(dir)?.sync_all()?;
        step()?;
        fs::remove_file(&self.file)
    }
}

/// Our files in one folder. Others are neither shown nor deleted.
fn versions_in(dir: &Path, sealer: &Sealer) -> Vec<Version> {
    let Ok(files) = fs::read_dir(dir) else {
        return Vec::new();
    };
    files
        .flatten()
        .filter_map(|file| {
            let name = file.file_name().into_string().ok()?;
            let (name, sealed) = match name.strip_suffix(".bin") {
                Some(name) => (name, cfg!(windows)),
                None if MAC => (name.strip_suffix(".enc")?, true),
                None => return None,
            };
            let (time, size) = name.split_once('-')?;
            Some(Version {
                time_ms: time.parse().ok()?,
                size: size.parse().ok()?,
                file: file.path(),
                sealed,
                sealer: sealer.clone(),
            })
        })
        .collect()
}

fn all_in(root: &Path, sealer: &Sealer) -> Vec<Version> {
    let Ok(dirs) = fs::read_dir(root) else {
        return Vec::new();
    };
    dirs.flatten()
        .flat_map(|dir| versions_in(&dir.path(), sealer))
        .collect()
}

/// Deletes unfinished encrypted files whose plain ones are gone: nobody is
/// going to finish them.
fn drop_unfinished(dir: &Path) {
    if !MAC {
        return;
    }
    for file in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = file.file_name();
        let version = name
            .to_str()
            .and_then(|name| name.strip_suffix(UNFINISHED)?.strip_suffix('.'))
            .and_then(|name| name.rsplit_once('.'))
            .filter(|(name, _)| {
                let parts = name.split_once('-');
                parts.is_some_and(|(time, size)| {
                    time.parse::<u64>().is_ok() && size.parse::<u64>().is_ok()
                })
            });
        if let Some((version, _)) = version
            && !dir.join(format!("{version}.bin")).exists()
        {
            let _ = fs::remove_file(file.path());
        }
    }
}

/// Drops versions past their time, then the oldest ones above `room` bytes.
fn clean(root: &Path, sealer: &Sealer, now_ms: u64, room: u64) {
    let mut all = all_in(root, sealer);
    all.sort_by_key(|version| version.time_ms);
    let mut total: u64 = all.iter().map(|version| version.size).sum();
    for version in all {
        if version.time_ms + KEEP_DAYS * DAY_MS >= now_ms && total <= room {
            break;
        }
        if version.remove().is_ok() {
            total -= version.size;
        }
    }
}

fn create_private(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn open_new(file: &Path) -> io::Result<fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_byte_comes_back() {
        let dir = tempfile::tempdir().unwrap();
        let versions = Versions::new(dir.path(), "me@web:22", true);
        let all: Vec<u8> = (0..=255).collect();
        let contents: [&[u8]; 6] = [
            "ключ=пароль 🐡\n".as_bytes(),
            b"\xcf\xf0\xe8\xe2\xe5\xf2\r\n", // Windows-1251
            b"\xef\xbb\xbfbom\r\nmixed\n",
            b"\xff\xfeU\0T\0F\0",
            &all,
            b"",
        ];
        for (at, data) in contents.iter().enumerate() {
            versions.keep("/etc/a", data, 1000 + at as u64).unwrap();
        }
        let kept: Vec<_> = versions.list("/etc/a");
        assert_eq!(kept.len(), contents.len());
        for (version, data) in kept.iter().rev().zip(contents) {
            assert_eq!(version.read().unwrap(), data);
            assert_eq!(version.size, data.len() as u64);
        }
        // Another file and another server have versions of their own.
        assert!(versions.list("/etc/b").is_empty());
        assert!(
            Versions::new(dir.path(), "me@db:22", true)
                .list("/etc/a")
                .is_empty()
        );
        if ENCRYPTS {
            let raw = fs::read(&kept.last().unwrap().file).unwrap();
            let hidden = "пароль".as_bytes();
            assert!(!raw.windows(hidden.len()).any(|part| part == hidden));
        }
    }

    #[test]
    fn repeats_are_not_kept_and_the_order_holds() {
        let dir = tempfile::tempdir().unwrap();
        let versions = Versions::new(dir.path(), "s", true);
        for (data, now) in [("a", 50), ("a", 60), ("b", 40), ("a", 40)] {
            versions.keep("/f", data.as_bytes(), now).unwrap();
        }
        let texts: Vec<_> = versions
            .list("/f")
            .iter()
            .map(|version| version.read().unwrap())
            .collect();
        assert_eq!(texts, [b"a", b"b", b"a"]);
    }

    #[test]
    fn a_month_is_kept_and_only_our_files_are_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let versions = Versions::new(dir.path(), "s", true);
        versions.keep("/old", b"1", DAY_MS).unwrap();
        versions.keep("/new", b"2", 20 * DAY_MS).unwrap();
        versions.keep("/new", b"333", 30 * DAY_MS).unwrap();
        let other = versions.dir_of("/old").join("notes.txt");
        fs::write(&other, "mine").unwrap();
        expire(dir.path(), 40 * DAY_MS);
        assert!(versions.list("/old").is_empty());
        assert_eq!(versions.list("/new").len(), 2);
        assert!(other.exists());
        // Too much altogether: the oldest goes first.
        clean(&versions.root, &versions.sealer, 40 * DAY_MS, 3);
        assert_eq!(versions.list("/new")[0].read().unwrap(), b"333");
        assert_eq!(versions.list("/new").len(), 1);
    }

    #[cfg(target_os = "macos")]
    mod mac {
        use super::*;

        fn versions(dir: &Path, sealer: &Sealer) -> Versions {
            Versions {
                sealer: sealer.clone(),
                ..Versions::new(dir, "s", true)
            }
        }

        /// As Boxfish kept it before it could encrypt here.
        fn put_plain(versions: &Versions, path: &str, time: u64, data: &[u8]) -> PathBuf {
            let dir = versions.dir_of(path);
            create_private(&dir).unwrap();
            let file = dir.join(name_of(time, data.len() as u64, "bin"));
            fs::write(&file, data).unwrap();
            file
        }

        fn files(root: &Path) -> Vec<PathBuf> {
            let dirs = fs::read_dir(root).into_iter().flatten().flatten();
            dirs.flat_map(|dir| fs::read_dir(dir.path()).unwrap().flatten())
                .map(|file| file.path())
                .collect()
        }

        fn endings(root: &Path) -> Vec<String> {
            let mut endings: Vec<_> = files(root)
                .iter()
                .map(|file| file.extension().unwrap().to_str().unwrap().to_string())
                .collect();
            endings.sort();
            endings
        }

        #[test]
        fn without_a_key_nothing_reaches_the_disk() {
            let dir = tempfile::tempdir().unwrap();
            let versions = versions(dir.path(), &Sealer::refused());
            let error = versions.keep("/f", b"SECRET", 1).unwrap_err();
            assert!(crate::text::io_text(&error).contains("Связка ключей"));
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

            // Old versions stay readable and as they were.
            let old = put_plain(&versions, "/f", 1, b"old");
            put_plain(&versions, "/g", 1, b"old");
            let moved = encrypt_all(&versions.root, &versions.sealer);
            assert_eq!((moved.done, moved.left), (0, 2));
            assert!(moved.error.is_some());
            assert_eq!(files(&versions.root).len(), 2);
            assert_eq!(fs::read(old).unwrap(), b"old");
            assert_eq!(versions.list("/f")[0].read().unwrap(), b"old");
        }

        #[test]
        fn another_key_does_not_open_a_version() {
            let dir = tempfile::tempdir().unwrap();
            versions(dir.path(), &Sealer::alone())
                .keep("/f", b"text", 1)
                .unwrap();
            let other = versions(dir.path(), &Sealer::alone());
            other.keep("/f", b"later", 2).unwrap();
            let list = other.list("/f");
            assert_eq!(list[0].read().unwrap(), b"later");
            let error = list[1].read().unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }

        #[test]
        fn old_versions_are_told_apart_whatever_they_begin_with() {
            let dir = tempfile::tempdir().unwrap();
            let sealer = Sealer::alone();
            let versions = versions(dir.path(), &sealer);
            // Even the very bytes of an encrypted version.
            let sealed = sealer.seal(b"inside").unwrap();
            let olds: [&[u8]; 5] = [&sealed, b"BXF1", b"", b"\0\xff", b"text"];
            for (at, old) in olds.iter().enumerate() {
                put_plain(&versions, "/f", 10 + at as u64, old);
            }
            versions.keep("/f", b"new", 100).unwrap();
            let read = || -> Vec<_> {
                let list = versions.list("/f");
                list.iter().rev().map(|v| v.read().unwrap()).collect()
            };
            let before = read();
            assert_eq!(before[..5], olds.map(<[u8]>::to_vec));
            assert_eq!(before[5], b"new");
            assert_eq!(plain(&versions.root, &sealer).len(), 5);

            let moved = encrypt_all(&versions.root, &sealer);
            assert_eq!((moved.done, moved.left), (5, 0), "{moved:?}");
            assert_eq!(read(), before);
            assert_eq!(endings(&versions.root), ["enc"; 6]);
            assert!(plain(&versions.root, &sealer).is_empty());
        }

        #[test]
        fn encrypting_can_be_cut_short_at_any_step() {
            for cut in 0.. {
                let dir = tempfile::tempdir().unwrap();
                let versions = versions(dir.path(), &Sealer::alone());
                put_plain(&versions, "/f", 7, b"precious");
                let mut steps = 0;
                let done = plain(&versions.root, &versions.sealer)[0].encrypt(|| {
                    steps += 1;
                    match steps > cut {
                        true => Err(io::Error::other("power cut")),
                        false => Ok(()),
                    }
                });
                let one = |versions: &Versions| {
                    let list = versions.list("/f");
                    assert_eq!(list.len(), 1, "cut {cut}: {:?}", files(&versions.root));
                    assert_eq!(list[0].time_ms, 7);
                    assert_eq!(list[0].read().unwrap(), b"precious", "cut {cut}");
                };
                one(&versions);
                // Unlike a mere error, a power cut may leave the file short.
                for file in files(&versions.root) {
                    if file.extension().is_some_and(|e| e == UNFINISHED) {
                        fs::write(file, b"BXF1 half").unwrap();
                    }
                }
                one(&versions);
                let again = encrypt_all(&versions.root, &versions.sealer);
                assert_eq!(again.done, usize::from(done.is_err()), "cut {cut}");
                one(&versions);
                assert_eq!(endings(&versions.root), ["enc"], "cut {cut}");
                if done.is_ok() {
                    assert_eq!(cut, 5);
                    break;
                }
            }
        }

        #[test]
        fn an_unreadable_file_in_the_way_is_not_written_over() {
            let dir = tempfile::tempdir().unwrap();
            let versions = versions(dir.path(), &Sealer::alone());
            put_plain(&versions, "/f", 7, b"old");
            let theirs = versions.dir_of("/f").join("7-3.enc");
            fs::write(&theirs, b"of a lost key").unwrap();
            assert_eq!(versions.list("/f")[0].read().unwrap(), b"old");
            assert_eq!(encrypt_all(&versions.root, &versions.sealer).done, 1);
            assert_eq!(fs::read(&theirs).unwrap(), b"of a lost key");
            assert_eq!(versions.list("/f")[0].read().unwrap(), b"old");
        }

        #[test]
        fn old_versions_are_deleted_only_when_asked_or_out_of_time() {
            let dir = tempfile::tempdir().unwrap();
            let versions = versions(dir.path(), &Sealer::for_dir(dir.path()));
            put_plain(&versions, "/old", DAY_MS, b"1");
            let kept = put_plain(&versions, "/new", 30 * DAY_MS, b"2");
            versions.keep("/new", b"3", 31 * DAY_MS).unwrap();
            expire(dir.path(), 40 * DAY_MS);
            assert!(versions.list("/old").is_empty());
            assert_eq!(unencrypted(dir.path()), 1);
            // What a cut left goes together with its version, no sooner.
            let part = kept.with_extension("1.part");
            fs::write(&part, "half").unwrap();
            let foreign = kept.with_file_name("notes.part");
            fs::write(&foreign, "mine").unwrap();
            drop_unfinished(kept.parent().unwrap());
            assert!(part.exists());
            let moved = delete_old(dir.path());
            assert_eq!((moved.done, moved.left), (1, 0));
            assert_eq!(unencrypted(dir.path()), 0);
            assert!(!part.exists() && foreign.exists());
            let left = versions.list("/new");
            assert_eq!(left.len(), 1);
            assert_eq!(left[0].read().unwrap(), b"3");
        }
    }
}
