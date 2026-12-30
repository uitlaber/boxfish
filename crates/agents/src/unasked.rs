//! Tells through the system what an agent did without a question: by "always
//! allow", by a temporary permission or on a host that allows everything.
//!
//! It never says the command, the path, the agent's explanation or the output:
//! the system keeps notifications unencrypted and shows them to anyone at the
//! screen.

use crate::{
    card::RequestCard,
    hub::{Agents, AgentsEvent},
};
use boxfish_mcp::{Action, JournalEntry, reveal, without_marks};
use gpui_kit::{Context, Entity, SharedString, Subscription, SystemNotification, Task};
use std::{collections::VecDeque, path::Path, time::Duration};

/// The start of the tags. After it come the folder of data, for a Boxfish with
/// another one may run beside this, and a number below [`KEPT`], taken in turn:
/// a notification may outlive the Boxfish that showed it, and the next one has
/// to know its tag to take it away.
const TAG: &str = "agent-acted-";
/// How often one notification may change, and the pause that ends it: what
/// comes after such a pause gets a notification of its own.
const GATHER: Duration = Duration::from_secs(10);
/// Notifications that stay with the system. Windows keeps the last twenty of a
/// program: more of these would push out the one about a waiting request.
const KEPT: usize = 10;

/// Actions told about in one notification.
struct Batch {
    tag: SharedString,
    count: usize,
    failed: usize,
    /// The last action, or the last one that failed.
    line: JournalEntry,
    /// The notification says all of the above.
    told: bool,
}

pub struct ActionNotices {
    card: Entity<RequestCard>,
    on: bool,
    batch: Option<Batch>,
    gathering: Option<Task<()>>,
    /// All the tags, see [`Self::tags`], and which is the next one to use.
    tags: Vec<SharedString>,
    next: usize,
    /// Notifications that are out, oldest first, and where a click leads.
    out: VecDeque<(SharedString, JournalEntry)>,
    _watch: Subscription,
}

impl ActionNotices {
    /// Takes away what an earlier Boxfish left: it cannot lead to its line any
    /// more. GPUI for Windows knows only the notifications of this process, so
    /// there the program does the same through the system, see [`Self::tags`].
    pub fn new(
        agents: &Entity<Agents>,
        card: Entity<RequestCard>,
        dir: &Path,
        on: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let tags = Self::tags(dir);
        for tag in &tags {
            cx.dismiss_system_notification(tag).detach();
        }
        Self {
            card,
            on,
            batch: None,
            gathering: None,
            tags,
            next: 0,
            out: VecDeque::new(),
            _watch: cx.subscribe(agents, |this, _, event: &AgentsEvent, cx| {
                if let AgentsEvent::Acted(entry) = event {
                    this.add(entry, cx);
                }
            }),
        }
    }

    /// All the tags of the Boxfish with this folder of data.
    pub fn tags(dir: &Path) -> Vec<SharedString> {
        let dir = std::path::absolute(dir).unwrap_or(dir.into());
        let mut dir = dir.display().to_string();
        if cfg!(windows) {
            dir = dir.to_lowercase();
        }
        // FNV-1a: the hash of the standard library may change with its version.
        let of = dir.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
        });
        let tag = |at| format!("{TAG}{of:016x}-{at}").into();
        (0..KEPT).map(tag).collect()
    }

    /// Off also takes away what is out.
    pub fn switch(&mut self, on: bool, cx: &mut Context<Self>) {
        self.on = on;
        if !on {
            self.batch = None;
            self.gathering = None;
            for (tag, _) in self.out.drain(..) {
                cx.dismiss_system_notification(&tag).detach();
            }
        }
    }

    /// Whether the notification with this tag is one of these.
    pub fn owns(tag: &str) -> bool {
        tag.starts_with(TAG)
    }

    /// The person clicked it. Gives the line of the journal to show; there is
    /// none for a notification of an earlier Boxfish.
    pub fn opened(&mut self, tag: &str) -> Option<JournalEntry> {
        // What comes next is counted anew. What came already and was not told
        // yet stays for the next turn.
        let seen = |batch: &Batch| batch.tag == tag && batch.told;
        if self.batch.as_ref().is_some_and(seen) {
            self.batch = None;
            self.gathering = None;
        }
        let (_, line) = self.out.iter().find(|(out, _)| out == tag)?;
        Some(line.clone())
    }

    fn add(&mut self, entry: &JournalEntry, cx: &mut Context<Self>) {
        if !self.on {
            return;
        }
        let failed = !is_done(entry);
        // The output stays with the journal alone.
        let line = JournalEntry {
            record: None,
            ..entry.clone()
        };
        if let Some(batch) = &mut self.batch {
            batch.count += 1;
            batch.failed += usize::from(failed);
            if failed || batch.failed == 0 {
                batch.line = line;
            }
            batch.told = false;
            return;
        }
        // The oldest notification has this tag, if it is still out: the new one
        // takes its place, and the system shows it as any other.
        let tag = self.tags[self.next].clone();
        self.next = (self.next + 1) % KEPT;
        self.batch = Some(Batch {
            tag,
            count: 1,
            failed: usize::from(failed),
            line,
            told: false,
        });
        self.tell(cx);
        self.gathering = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(GATHER).await;
                let more = this.update(cx, |this, cx| {
                    if this.batch.as_ref().is_none_or(|batch| batch.told) {
                        this.batch = None;
                        return false;
                    }
                    this.tell(cx);
                    true
                });
                if !more.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    fn tell(&mut self, cx: &mut Context<Self>) {
        // A request that waits comes first: the next turn tells about this.
        if self.card.read(cx).announced_within(GATHER, cx) {
            return;
        }
        let Some(batch) = &mut self.batch else {
            return;
        };
        batch.told = true;
        let (title, body) = words(batch);
        let (tag, line) = (batch.tag.clone(), batch.line.clone());
        self.out.retain(|(out, _)| *out != tag);
        self.out.push_back((tag.clone(), line));
        // GPUI for Windows hides the earlier one with this tag first, and shows
        // nothing if that fails. Hidden here, a failure is only logged.
        if cfg!(windows) {
            cx.dismiss_system_notification(&tag).detach();
        }
        cx.show_system_notification(SystemNotification {
            tag,
            title: title.into(),
            body: body.into(),
            actions: Vec::new(),
        });
    }
}

fn is_done(entry: &JournalEntry) -> bool {
    entry.unasked.is_some_and(|it| it.done)
}

/// The kind of an action, in the middle of a sentence.
fn kind(entry: &JournalEntry) -> &'static str {
    match entry.unasked.map(|it| it.action) {
        Some(Action::RunCommand) => t!("команда"),
        Some(Action::WriteFile) => t!("запись файла"),
        Some(Action::DockerStart) => t!("запуск контейнера"),
        Some(Action::DockerStop) => t!("остановка контейнера"),
        Some(Action::DockerRestart) => t!("перезапуск контейнера"),
        // Reading is not told about.
        _ => t!("действие"),
    }
}

/// The title and the body.
fn words(batch: &Batch) -> (String, String) {
    let line = &batch.line;
    let what = kind(line);
    let result = match is_done(line) {
        true => t!("успешно"),
        false => t!("ошибка"),
    };
    // The host goes first: a long name of an agent cannot push it out.
    let host = short(&reveal(&line.host).text);
    let agent = short(&line.agent);
    let who = match agent.is_empty() {
        true => t!("{host}. Агент не назвал себя", host = host),
        false => t!("{host}. Агент: {agent}", host = host, agent = agent),
    };
    let count = batch.count;
    match (count, batch.failed) {
        (1, _) => {
            let title = t!("{what} без вопроса: {result}", what = what, result = result);
            (crate::page::capitalized(&title), who)
        }
        (_, 0) => (
            t!("Действий без вопроса: {count}", count = count),
            t!("Последнее: {what}. {who}", what = what, who = who),
        ),
        (_, failed) => (
            t!(
                "Действий без вопроса: {count}, ошибок: {failed}",
                count = count,
                failed = failed
            ),
            t!("Ошибка: {what}. {who}", what = what, who = who),
        ),
    }
}

/// A name on one line, without marks of what was hidden in it. An agent names
/// itself as it likes.
fn short(revealed: &str) -> String {
    const MOST: usize = 40;
    let name = without_marks(revealed);
    match name.char_indices().nth(MOST) {
        Some((at, _)) => format!("{}…", name[..at].trim_end()),
        None => name,
    }
}
