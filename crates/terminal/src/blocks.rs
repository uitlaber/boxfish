//! Commands on the screen: where each begins and ends, how long it ran and
//! how it finished, from the marks a shell sends (OSC 133).
//!
//! The cells of a prompt and of the command typed after it are tagged through
//! the hyperlink of the emulator's cells, so the tags move with the text when
//! it scrolls, wraps anew or is erased.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use alacritty_terminal::term::cell::{Cell, Hyperlink};

const TAG: &str = "boxfish-block:";
/// Older commands lose their colour; the text stays.
const KEPT: usize = 5_000;
/// Longer sequences are not ours. The longest path has 4096 bytes.
const LONGEST: usize = 4_200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockState {
    Running,
    Done {
        /// `None` when the shell did not say.
        code: Option<i32>,
        took: Duration,
    },
}

/// A command as it stands in the visible part of the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    pub id: u64,
    /// The first and the last visible row.
    pub rows: (usize, usize),
    /// The last row of the command itself and the first free column after it,
    /// when that row is visible.
    pub head: Option<(usize, usize)>,
    pub state: BlockState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    Prompt,
    Command,
}

/// The command and the part of it a cell belongs to.
pub(crate) fn tag_of(cell: &Cell) -> Option<(u64, Part)> {
    let link = cell.hyperlink()?;
    let (part, id) = link.uri().strip_prefix(TAG)?.split_once(':')?;
    let part = match part {
        "p" => Part::Prompt,
        "c" => Part::Command,
        _ => return None,
    };
    Some((id.parse().ok()?, part))
}

pub(crate) fn is_tag(link: &Hyperlink) -> bool {
    link.uri().starts_with(TAG)
}

fn tag(id: u64, part: Part) -> String {
    let part = match part {
        Part::Prompt => 'p',
        Part::Command => 'c',
    };
    format!("\x1b]8;id=bf{part}{id};{TAG}{part}:{id}\x1b\\")
}

#[derive(Default)]
enum Scan {
    #[default]
    Text,
    Escape,
    Osc(Vec<u8>),
    /// The escape of the closing `ESC \` has come.
    OscEnd(Vec<u8>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The shell waits for a command.
    Prompt,
    Running(Instant),
}

#[derive(Default)]
pub(crate) struct Blocks {
    scan: Scan,
    last: u64,
    stage: Option<Stage>,
    done: BTreeMap<u64, (Option<i32>, Duration)>,
    /// Those that ended since they were last asked about.
    pub ended: Vec<(u64, Option<i32>, Duration)>,
    /// Where the shell stood at its last prompt.
    pub folder: Option<String>,
}

impl Blocks {
    /// How many of `bytes` to give to the emulator before calling [`Self::mark`],
    /// and the mark that ends there.
    pub fn next(&mut self, bytes: &[u8]) -> (usize, Option<Vec<u8>>) {
        let mut at = 0;
        while at < bytes.len() {
            let byte = bytes[at];
            at += 1;
            match &mut self.scan {
                Scan::Text => match bytes[at - 1..].iter().position(|b| *b == 0x1b) {
                    Some(skip) => {
                        at += skip;
                        self.scan = Scan::Escape;
                    }
                    None => return (bytes.len(), None),
                },
                Scan::Escape => {
                    self.scan = match byte {
                        b']' => Scan::Osc(Vec::new()),
                        0x1b => Scan::Escape,
                        _ => Scan::Text,
                    }
                }
                Scan::Osc(text) => match byte {
                    0x07 => {
                        let text = std::mem::take(text);
                        self.scan = Scan::Text;
                        if let Some(mark) = text.strip_prefix(b"133;") {
                            return (at, Some(mark.to_vec()));
                        }
                    }
                    0x1b => self.scan = Scan::OscEnd(std::mem::take(text)),
                    0x18 | 0x1a => self.scan = Scan::Text,
                    _ if text.len() < LONGEST => text.push(byte),
                    _ => self.scan = Scan::Text,
                },
                Scan::OscEnd(text) => {
                    let text = std::mem::take(text);
                    self.scan = match byte {
                        b']' => Scan::Osc(Vec::new()),
                        0x1b => Scan::Escape,
                        _ => Scan::Text,
                    };
                    if byte == b'\\'
                        && let Some(mark) = text.strip_prefix(b"133;")
                    {
                        return (at, Some(mark.to_vec()));
                    }
                }
            }
        }
        (at, None)
    }

    /// Takes a mark; gives what to feed to the emulator so that the cells that
    /// come next are tagged.
    pub fn mark(&mut self, mark: &[u8]) -> Option<String> {
        let mark = std::str::from_utf8(mark).ok()?;
        if let Some(folder) = mark.strip_prefix("W;") {
            self.folder = Some(folder.to_string()).filter(|folder| !folder.is_empty());
            return None;
        }
        let mut parts = mark.split(';');
        match parts.next()? {
            "A" => {
                // A prompt without the end of the command before it.
                self.finish(None);
                self.last += 1;
                self.stage = Some(Stage::Prompt);
                Some(tag(self.last, Part::Prompt))
            }
            // The prompt of a further line of the same command.
            "P" if self.stage == Some(Stage::Prompt) => Some(tag(self.last, Part::Prompt)),
            "B" if self.stage == Some(Stage::Prompt) => Some(tag(self.last, Part::Command)),
            "C" if self.stage == Some(Stage::Prompt) => {
                self.stage = Some(Stage::Running(Instant::now()));
                Some("\x1b]8;;\x1b\\".into())
            }
            "D" => {
                self.finish(parts.next().and_then(|code| code.parse().ok()));
                None
            }
            _ => None,
        }
    }

    fn finish(&mut self, code: Option<i32>) {
        if let Some(Stage::Running(since)) = self.stage {
            let took = since.elapsed();
            self.stage = None;
            self.done.insert(self.last, (code, took));
            self.ended.push((self.last, code, took));
            if self.done.len() > KEPT {
                self.done.pop_first();
            }
        }
    }

    /// The command being typed or running.
    pub fn current(&self) -> u64 {
        self.last
    }

    pub fn at_prompt(&self) -> bool {
        self.stage == Some(Stage::Prompt)
    }

    pub fn any(&self) -> bool {
        self.last > 0
    }

    pub fn state(&self, id: u64) -> Option<BlockState> {
        if let Some((code, took)) = self.done.get(&id) {
            return Some(BlockState::Done {
                code: *code,
                took: *took,
            });
        }
        let running = id == self.last && matches!(self.stage, Some(Stage::Running(_)));
        running.then_some(BlockState::Running)
    }
}
