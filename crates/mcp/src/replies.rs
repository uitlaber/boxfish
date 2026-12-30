//! What agents got back, kept on disk for a month. Output and files may hold
//! secrets, so every record is encrypted for the current user, see
//! [`boxfish_core::seal`]. Where that cannot be done nothing is written.

use crate::types::{JournalEntry, Record};
use boxfish_core::seal::Sealer;
use data_encoding::BASE64;
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const DIR: &str = "agent-replies";
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const KEEP_DAYS: u64 = 30;
/// All files together, bytes.
const MAX_TOTAL: u64 = 200 * 1024 * 1024;

pub(crate) struct Replies {
    dir: Option<PathBuf>,
    sealer: Option<Sealer>,
    on: AtomicBool,
}

impl Replies {
    pub(crate) fn new(dir: Option<&Path>) -> Self {
        Self {
            dir: dir.map(|dir| dir.join(DIR)),
            sealer: dir.map(Sealer::for_dir),
            on: AtomicBool::new(true),
        }
    }

    pub(crate) fn switch(&self, on: bool) {
        self.on.store(on, Ordering::SeqCst);
    }

    /// Our files with their days, oldest first. Other files are not touched.
    fn files(&self) -> Vec<(u64, PathBuf)> {
        let Some(dir) = self.dir.as_ref().and_then(|dir| fs::read_dir(dir).ok()) else {
            return Vec::new();
        };
        let mut files: Vec<(u64, PathBuf)> = dir
            .flatten()
            .filter_map(|file| {
                let name = file.file_name().into_string().ok()?;
                let day = name.strip_prefix("day-")?.strip_suffix(".txt")?;
                Some((day.parse().ok()?, file.path()))
            })
            .collect();
        files.sort();
        files
    }

    /// Keeps the record and returns the key to find it by, or an empty one.
    pub(crate) fn save(&self, time_ms: u64, record: &Record) -> String {
        let write = || {
            let dir = self.dir.as_ref()?;
            // This runs between the agents: they do not wait for a person
            // whom the Keychain asks. The record is then only in memory.
            let sealer = self.sealer.as_ref()?;
            let sealed = sealer.seal_soon(&serde_json::to_vec(record).ok()?)?;
            let key = boxfish_core::model::new_id();
            let line = format!("{key} {}\n", BASE64.encode(&sealed));
            let day = time_ms / DAY_MS;
            if !self.make_room(day, line.len() as u64) {
                return None;
            }
            fs::create_dir_all(dir).ok()?;
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(file_of(dir, day))
                .and_then(|mut file| file.write_all(line.as_bytes()))
                .ok()?;
            Some(key)
        };
        match self.on.load(Ordering::SeqCst) {
            true => write().unwrap_or_default(),
            false => String::new(),
        }
    }

    /// Drops the oldest days when the files have grown too large.
    fn make_room(&self, today: u64, more: u64) -> bool {
        let mut files: Vec<(u64, PathBuf, u64)> = self
            .files()
            .into_iter()
            .map(|(day, path)| {
                let size = fs::metadata(&path).map_or(0, |meta| meta.len());
                (day, path, size)
            })
            .collect();
        let mut total: u64 = more + files.iter().map(|file| file.2).sum::<u64>();
        while total > MAX_TOTAL {
            match files.first() {
                Some((day, path, size)) if *day < today && fs::remove_file(path).is_ok() => {
                    total -= size;
                    files.remove(0);
                }
                _ => return false,
            }
        }
        true
    }

    /// Deletes what is older than a month.
    pub(crate) fn expire(&self, now_ms: u64) {
        let today = now_ms / DAY_MS;
        for (day, path) in self.files() {
            if day + KEEP_DAYS < today {
                let _ = fs::remove_file(path);
            }
        }
    }

    /// The records of these lines that are still there and can be read.
    pub(crate) fn load(&self, entries: &[JournalEntry]) -> HashMap<String, Arc<Record>> {
        let mut found = HashMap::new();
        let (Some(dir), Some(sealer)) = (&self.dir, &self.sealer) else {
            return found;
        };
        let mut days: HashMap<u64, HashSet<&str>> = HashMap::new();
        for entry in entries.iter().filter(|entry| !entry.reply.is_empty()) {
            days.entry(entry.time_ms / DAY_MS)
                .or_default()
                .insert(&entry.reply);
        }
        for (day, keys) in days {
            let Ok(file) = fs::File::open(file_of(dir, day)) else {
                continue;
            };
            for line in BufReader::new(file).lines().map_while(Result::ok) {
                let Some((key, sealed)) = line.split_once(' ') else {
                    continue;
                };
                if !keys.contains(key) {
                    continue;
                }
                let record = BASE64
                    .decode(sealed.as_bytes())
                    .ok()
                    .and_then(|sealed| sealer.unseal(&sealed).ok()?)
                    .and_then(|open| serde_json::from_slice(&open).ok());
                if let Some(record) = record {
                    found.insert(key.to_string(), Arc::new(record));
                }
            }
        }
        found
    }

    pub(crate) fn clear(&self) -> io::Result<()> {
        for (_, path) in self.files() {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

fn file_of(dir: &Path, day: u64) -> PathBuf {
    dir.join(format!("day-{day}.txt"))
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod tests {
    use super::*;
    use crate::types::Outcome;

    fn entry(time_ms: u64, reply: String) -> JournalEntry {
        JournalEntry {
            time_ms,
            agent: String::new(),
            agent_id: 1,
            role: String::new(),
            project: String::new(),
            phone: false,
            pass: false,
            host_id: String::new(),
            host: String::new(),
            action: "run_command".into(),
            subject: String::new(),
            outcome: Outcome::Done,
            detail: String::new(),
            reply,
            record: None,
            unasked: None,
        }
    }

    fn record(text: &str) -> Record {
        Record {
            subject: "cat .env".into(),
            reason: String::new(),
            parts: vec![(not_text!("Ответ").into(), text.into())],
        }
    }

    #[test]
    fn records_are_encrypted_and_come_back() {
        let dir = tempfile::tempdir().unwrap();
        let replies = Replies::new(Some(dir.path()));
        let now = 100 * DAY_MS;
        let key = replies.save(now, &record(not_text!("SECRET=пароль")));
        assert!(!key.is_empty());
        let text = fs::read_to_string(&replies.files()[0].1).unwrap();
        let sealed = BASE64
            .decode(text.trim().split_once(' ').unwrap().1.as_bytes())
            .unwrap();
        for hidden in ["SECRET", not_text!("пароль"), "cat .env"] {
            let hidden = hidden.as_bytes();
            assert!(!sealed.windows(hidden.len()).any(|part| part == hidden));
        }
        let again = Replies::new(Some(dir.path()));
        let loaded = again.load(&[entry(now, key.clone())]);
        assert_eq!(*loaded[&key], record(not_text!("SECRET=пароль")));
        // A damaged file gives nothing instead of failing.
        fs::write(&replies.files()[0].1, format!("{key} AAAA\nrubbish\n")).unwrap();
        assert!(again.load(&[entry(now, key)]).is_empty());
    }

    #[test]
    fn a_month_is_kept_and_only_our_files_are_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let replies = Replies::new(Some(dir.path()));
        for day in [60, 69, 70, 100] {
            replies.save(day * DAY_MS, &record("x"));
        }
        let other = dir.path().join(DIR).join("notes.txt");
        fs::write(&other, "mine").unwrap();
        replies.expire(100 * DAY_MS + 5);
        let days = |replies: &Replies| -> Vec<u64> {
            replies.files().into_iter().map(|(day, _)| day).collect()
        };
        assert_eq!(days(&replies), [70, 100]);
        replies.clear().unwrap();
        assert!(days(&replies).is_empty());
        assert!(other.exists());
    }

    #[test]
    fn switched_off_nothing_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let replies = Replies::new(Some(dir.path()));
        replies.switch(false);
        assert_eq!(replies.save(DAY_MS, &record("x")), "");
        assert!(replies.files().is_empty());
    }
}
