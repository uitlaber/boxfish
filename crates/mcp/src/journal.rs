//! The journal of agent actions and the saved "always allow" rules.

use crate::types::{JournalEntry, RECORDS, Rule};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const JOURNAL_FILE: &str = "agent-journal.jsonl";
const RULES_FILE: &str = "agent-rules.json";

pub(crate) struct Journal {
    file: Option<PathBuf>,
    max_file: u64,
    max_memory: usize,
    recent: Mutex<VecDeque<JournalEntry>>,
}

impl Journal {
    pub(crate) fn open(dir: Option<&Path>, max_file: u64, max_memory: usize) -> Self {
        let file = dir.map(|dir| dir.join(JOURNAL_FILE));
        let mut recent = VecDeque::new();
        // What earlier runs did, so the window has something to show at start.
        let files = file
            .iter()
            .flat_map(|file| [file.with_extension("jsonl.1"), file.clone()]);
        for text in files.filter_map(|file| fs::read_to_string(file).ok()) {
            for line in text.lines() {
                if let Ok(entry) = serde_json::from_str(line) {
                    recent.push_back(entry);
                    if recent.len() > max_memory {
                        recent.pop_front();
                    }
                }
            }
        }
        Self {
            file,
            max_file,
            max_memory,
            recent: Mutex::new(recent),
        }
    }

    pub(crate) fn add(&self, entry: &JournalEntry) {
        let mut recent = self.recent.lock().unwrap();
        recent.push_back(entry.clone());
        if recent.len() > self.max_memory {
            recent.pop_front();
        }
        if let Some(old) = recent.len().checked_sub(RECORDS + 1) {
            recent[old].record = None;
        }
        // Written under the lock, so lines of concurrent requests do not mix.
        if let Some(file) = &self.file {
            let _ = self.append(file, entry);
        }
    }

    fn append(&self, file: &Path, entry: &JournalEntry) -> io::Result<()> {
        let mut line = serde_json::to_string(entry)?;
        line.push('\n');
        let size = fs::metadata(file).map(|meta| meta.len()).unwrap_or(0);
        // One older file is kept, so the journal never takes more than twice the limit.
        if size > 0 && size + line.len() as u64 > self.max_file {
            let old = file.with_extension("jsonl.1");
            let _ = fs::remove_file(&old);
            fs::rename(file, &old)?;
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)?
            .write_all(line.as_bytes())
    }

    /// Forgets every line, on disk too.
    pub(crate) fn clear(&self) -> io::Result<()> {
        let mut recent = self.recent.lock().unwrap();
        for file in self
            .file
            .iter()
            .flat_map(|file| [file.with_extension("jsonl.1"), file.clone()])
        {
            match fs::remove_file(file) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        recent.clear();
        Ok(())
    }

    /// Newest last.
    pub(crate) fn recent(&self, limit: usize) -> Vec<JournalEntry> {
        let recent = self.recent.lock().unwrap();
        let skip = recent.len().saturating_sub(limit);
        recent.iter().skip(skip).cloned().collect()
    }
}

#[derive(Default, Serialize, Deserialize)]
struct RulesFile {
    #[serde(default)]
    rules: Vec<Rule>,
}

pub(crate) fn load_rules(dir: Option<&Path>) -> Vec<Rule> {
    let Some(dir) = dir else {
        return Vec::new();
    };
    // An unreadable file means no rules: asking again is the safe side.
    fs::read_to_string(dir.join(RULES_FILE))
        .ok()
        .and_then(|text| serde_json::from_str::<RulesFile>(&text).ok())
        .map(|file| file.rules)
        .unwrap_or_default()
}

pub(crate) fn save_rules(dir: Option<&Path>, rules: &[Rule]) -> io::Result<()> {
    let Some(dir) = dir else {
        return Ok(());
    };
    fs::create_dir_all(dir)?;
    let file = RulesFile {
        rules: rules.to_vec(),
    };
    let text = serde_json::to_string_pretty(&file)?;
    let path = dir.join(RULES_FILE);
    let temp = dir.join(format!("{RULES_FILE}.tmp"));
    fs::write(&temp, text)?;
    fs::rename(&temp, &path)
}

#[cfg(test)]
mod older_lines {
    use super::*;

    #[test]
    fn a_line_from_before_roles_still_loads() {
        let line = r#"{"time_ms":1,"agent":"a","agent_id":2,"host_id":"h","host":"web","action":"run_command","subject":"ls","outcome":"done","detail":""}"#;
        let entry: JournalEntry = serde_json::from_str(line).unwrap();
        assert_eq!((entry.role.as_str(), entry.project.as_str()), ("", ""));
        assert!(!entry.phone && !entry.pass);
        // And a line without the mark is written as it was before.
        assert!(!serde_json::to_string(&entry).unwrap().contains("pass"));
    }
}
