//! What a running or finished operation looks like, and where downloads go.

use crate::paths::LocalNames;
use boxfish_core::ssh::{FileEntry, FileKind};
use gpui_kit::{SharedString, Task};
use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    pub local: PathBuf,
    pub remote: String,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferKind {
    Upload,
    Download,
    Delete,
    /// Something else that failed: a rename, a new folder, an editor launch.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferState {
    Running,
    Done,
    Cancelled,
    Failed(String),
    /// Some files can only be written straight over the old ones; the person
    /// has to agree first.
    NeedsInPlace,
}

/// One line at the bottom of the panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferInfo {
    pub kind: TransferKind,
    pub name: SharedString,
    /// Bytes, or items for a delete.
    pub done: u64,
    pub total: u64,
    pub state: TransferState,
}

pub(crate) struct Job {
    pub id: u64,
    pub info: TransferInfo,
    /// Set by the cancel button; the running task reads it.
    pub stop: Rc<Cell<bool>>,
    /// Files waiting for permission to be written in place.
    pub refused: Vec<Step>,
    pub _task: Option<Task<()>>,
}

impl Job {
    pub fn percent(&self) -> u32 {
        match self.info.total {
            0 if self.info.state == TransferState::Done => 100,
            0 => 0,
            total => ((self.info.done.min(total) as f64 / total as f64) * 100.).floor() as u32,
        }
    }
}

/// Where each item of a remote folder lands under `top` on this computer.
/// Names are made safe and kept distinct. Links to folders and special files
/// are left out.
pub(crate) fn plan_folder(
    listing: &[(Vec<String>, FileEntry)],
    top: &Path,
) -> (Vec<PathBuf>, Vec<Step>) {
    let mut folders = vec![top.to_path_buf()];
    let mut steps = Vec::new();
    let mut places: HashMap<Vec<String>, PathBuf> = HashMap::from([(Vec::new(), top.into())]);
    let mut names: HashMap<Vec<String>, LocalNames> = HashMap::new();
    for (relative, entry) in listing {
        let Some((name, prefix)) = relative.split_last() else {
            continue;
        };
        let is_dir = entry.kind == FileKind::Dir;
        let is_file = entry.kind == FileKind::File
            || (entry.kind == FileKind::Symlink && !entry.target_is_dir);
        if !is_dir && !is_file {
            continue;
        }
        let Some(folder) = places.get(prefix) else {
            continue;
        };
        let claimed = names
            .entry(prefix.to_vec())
            .or_default()
            .claim(name, |_| false);
        let local = folder.join(claimed);
        if is_dir {
            folders.push(local.clone());
            places.insert(relative.clone(), local);
        } else {
            steps.push(Step {
                local,
                remote: entry.path.clone(),
                size: entry.size,
            });
        }
    }
    (folders, steps)
}

/// The name shown for a set of items: `a.txt` or `3 объекта`.
pub(crate) fn label_for(names: &[&str]) -> SharedString {
    match names {
        [one] => SharedString::from(one.to_string()),
        many => plural!(many.len(), "объект", "объекта", "объектов").into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, kind: FileKind) -> FileEntry {
        FileEntry {
            name: crate::paths::file_name(path).into(),
            path: path.into(),
            kind,
            size: 3,
            modified: None,
            permissions: None,
            target_is_dir: false,
        }
    }

    #[test]
    fn hostile_names_stay_inside_the_chosen_folder() {
        let names = |parts: &[&str]| parts.iter().map(|p| p.to_string()).collect::<Vec<_>>();
        let listing = vec![
            (names(&["..\\..\\evil"]), entry("/r/x", FileKind::File)),
            (names(&["C:"]), entry("/r/C:", FileKind::Dir)),
            (names(&["C:", "con"]), entry("/r/C:/con", FileKind::File)),
            (names(&["A.txt"]), entry("/r/A.txt", FileKind::File)),
            (names(&["a.txt"]), entry("/r/a.txt", FileKind::File)),
            (names(&["pipe"]), entry("/r/pipe", FileKind::Other)),
        ];
        let top = Path::new("top");
        let (folders, steps) = plan_folder(&listing, top);
        assert_eq!(folders, [top.to_path_buf(), top.join("C_")]);
        let locals: Vec<_> = steps.iter().map(|s| s.local.clone()).collect();
        assert_eq!(
            locals,
            [
                top.join(".._.._evil"),
                top.join("C_").join("_con"),
                top.join("A.txt"),
                top.join("a (2).txt"),
            ]
        );
    }
}
