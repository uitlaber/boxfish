//! Snippet changes, and turning a saved command into terminal input.

use boxfish_core::model::{HostId, Snippet};
use boxfish_core::store::Store;

/// Where a snippet lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner {
    /// "For all hosts".
    Shared,
    Host(HostId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnippetChange {
    Add {
        owner: Owner,
        snippet: Snippet,
    },
    /// New texts; a different `owner` also moves it to the end there.
    Edit {
        owner: Owner,
        snippet: Snippet,
    },
    Delete {
        id: String,
    },
    /// Reorders, or moves between a host and the shared ones. Lands in front
    /// of `before`, or at the end without it.
    Move {
        id: String,
        to: Owner,
        before: Option<String>,
    },
}

fn list<'a>(store: &'a mut Store, owner: &Owner) -> Option<&'a mut Vec<Snippet>> {
    match owner {
        Owner::Shared => Some(&mut store.shared_snippets),
        Owner::Host(id) => store.host_mut(id).map(|host| &mut host.snippets),
    }
}

fn find(store: &Store, id: &str) -> Option<(Owner, usize)> {
    let at = |list: &[Snippet]| list.iter().position(|s| s.id == id);
    if let Some(at) = at(&store.shared_snippets) {
        return Some((Owner::Shared, at));
    }
    let mut hosts = store.hosts.iter();
    hosts.find_map(|host| Some((Owner::Host(host.id.clone()), at(&host.snippets)?)))
}

impl SnippetChange {
    /// Changes the store in memory; `false` when what it refers to is gone.
    /// Save with [`Store::save_hosts`].
    pub fn apply(&self, store: &mut Store) -> bool {
        match self {
            Self::Add { owner, snippet } => match list(store, owner) {
                Some(list) => {
                    list.push(snippet.clone());
                    true
                }
                None => false,
            },
            Self::Edit { owner, snippet } => {
                let Some((from, at)) = find(store, &snippet.id) else {
                    return false;
                };
                if list(store, owner).is_none() {
                    return false;
                }
                if from == *owner {
                    list(store, owner).expect("just checked")[at] = snippet.clone();
                } else {
                    list(store, &from).expect("just found").remove(at);
                    list(store, owner)
                        .expect("just checked")
                        .push(snippet.clone());
                }
                true
            }
            Self::Delete { id } => match find(store, id) {
                Some((owner, at)) => {
                    list(store, &owner).expect("just found").remove(at);
                    true
                }
                None => false,
            },
            Self::Move { id, to, before } => {
                let Some((from, at)) = find(store, id) else {
                    return false;
                };
                if list(store, to).is_none() || before.as_deref() == Some(id) {
                    return false;
                }
                let snippet = list(store, &from).expect("just found").remove(at);
                let target = list(store, to).expect("just checked");
                let position = before
                    .as_ref()
                    .and_then(|before| target.iter().position(|s| s.id == *before))
                    .unwrap_or(target.len());
                target.insert(position, snippet);
                true
            }
        }
    }
}

/// Drops what could make the text on screen differ from what is sent: control
/// characters other than tab and newline, and invisible direction overrides.
pub fn visible(command: &str) -> String {
    let command = command.replace("\r\n", "\n").replace('\r', "\n");
    command
        .chars()
        .filter(|c| {
            matches!(c, '\n' | '\t')
                || !(c.is_control()
                    || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}' | '\u{feff}'))
        })
        .collect()
}

/// The command ready to be put on the prompt: nothing at the end presses
/// Enter. Lines are separated by `\n`; hand the text to
/// `TerminalView::paste_text`, which uses bracketed paste or asks first.
pub fn paste_text(command: &str) -> String {
    visible(command)
        .trim_end_matches(['\n', '\t', ' '])
        .to_string()
}

/// The keys that run the command at once: every line followed by Enter.
pub fn run_bytes(command: &str) -> Vec<u8> {
    let mut text = paste_text(command).replace('\n', "\r");
    text.push('\r');
    text.into_bytes()
}
