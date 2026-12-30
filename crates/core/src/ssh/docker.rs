//! The server's containers: what `docker` is asked and what its answers mean.
//! Nothing is installed or written there.
//!
//! Every text from the server is untrusted: it is cleaned before anyone sees
//! it, and only a checked id or time goes back into a command.

use super::session::{ExecOptions, exec, open_shell};
use super::{Events, PtySize, Session, Shell, SshError, Task, runtime};
use russh::ChannelMsg;
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

const LIST: &str = "docker ps -a --no-trunc --format '{{json .}}'";
const VERSION: &str = "docker version --format '{{.Server.Version}}'";
const STATS: &str = "docker stats --no-stream --no-trunc --format '{{json .}}'";

/// Lines of the past a followed log starts with.
pub const LOG_TAIL: usize = 500;
/// Characters of one line of a log; the rest is dropped.
pub const LOG_LINE: usize = 4_000;
/// Columns a tab stands for.
const TAB: usize = 8;

/// The full id of a container: 64 hexadecimal digits, so it is safe in a
/// command.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContainerId(String);

impl ContainerId {
    pub fn new(text: &str) -> Option<Self> {
        (text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| Self(text.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerState {
    Running,
    Restarting,
    Paused,
    Created,
    Exited,
    Removing,
    Dead,
    Unknown,
}

impl ContainerState {
    /// Nothing runs in it: it can be started.
    pub fn is_stopped(self) -> bool {
        matches!(self, Self::Created | Self::Exited | Self::Dead)
    }
}

/// The unit of the time `docker ps` says a container has been up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Year,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    pub id: ContainerId,
    pub name: String,
    pub image: String,
    pub state: ContainerState,
    /// Its own check says it is not well.
    pub unhealthy: bool,
    /// What its own check says: `healthy`, `unhealthy` or `starting`.
    pub health: Option<&'static str>,
    /// The ports as Docker writes them.
    pub ports: String,
    /// The code of the last run, when it has ended or starts again.
    pub exit_code: Option<i32>,
    /// How long it has been running.
    pub up: Option<(u32, Unit)>,
    /// The project of Docker Compose it belongs to.
    pub project: Option<String>,
}

/// What a running container takes.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Usage {
    /// Percent of one processor.
    pub cpu: Option<f32>,
    /// In bytes.
    pub memory: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerError {
    /// There is no `docker` command.
    NotInstalled,
    /// The person may not use Docker's socket.
    Denied,
    /// The daemon does not answer.
    Down,
    /// Anything else, in Docker's words.
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockerAction {
    Start,
    Stop,
    Restart,
}

impl DockerAction {
    /// The command exactly as it runs.
    pub fn command(self, id: &ContainerId) -> String {
        let verb = match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
        };
        format!("docker {verb} {}", id.as_str())
    }
}

/// A shell inside a running container: bash when it has one, else sh. Only the
/// checked id varies, and the login shell of the server, whichever it is, takes
/// the single quotes as they are.
pub fn exec_command(id: &ContainerId) -> String {
    format!(
        "docker exec -it {} sh -c 'command -v bash >/dev/null 2>&1 && exec bash || exec sh'",
        id.as_str()
    )
}

/// Why there was no shell in a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecFailure {
    /// The image has no shell, as distroless ones.
    NoShell,
    /// There is no such container.
    Gone,
    /// It is stopped, paused or starting again.
    NotRunning,
    Docker(DockerError),
}

/// Reads why `docker exec` failed from how it ended and what it printed first.
/// `None` when the shell was in: only words Docker itself starts with count, so
/// a person's `exit 127` after their own commands is just an exit.
pub fn exec_failure(code: Option<u32>, head: &str) -> Option<ExecFailure> {
    if code == Some(0) {
        return None;
    }
    let said = head
        .lines()
        .map(|line| clean_text(line.trim()))
        .filter(|line| !line.is_empty())
        .take(4)
        .find(|line| {
            let line = line.to_lowercase();
            [
                "oci runtime exec failed",
                "error response from daemon",
                "error: no such container",
                "permission denied while trying to connect",
                "cannot connect to the docker daemon",
                "failed to connect to the docker api",
            ]
            .iter()
            .any(|start| line.starts_with(start))
                || line.ends_with("docker: not found")
                || line.ends_with("docker: command not found")
                || line.ends_with("unknown command: docker")
        })?;
    let lower = said.to_lowercase();
    Some(if lower.contains("executable file not found") {
        ExecFailure::NoShell
    } else if lower.contains("no such container") {
        ExecFailure::Gone
    } else if ["is not running", "is paused", "is restarting"]
        .iter()
        .any(|words| lower.contains(words))
    {
        ExecFailure::NotRunning
    } else {
        ExecFailure::Docker(diagnose(code, &said))
    })
}

/// A time of `docker logs --timestamps`, and nothing else.
fn is_stamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    (20..=40).contains(&bytes.len())
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[10] == b'T'
        && bytes
            .iter()
            .all(|b| b.is_ascii_digit() || b"-:.+TZ".contains(b))
}

/// `--since` of `docker logs`, and nothing but it, so it is safe in a
/// command: an age such as `90s`, `10m` or `1h30m`, or a time with its zone
/// such as `2026-01-02T15:04:05Z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogSince(String);

impl LogSince {
    pub fn new(text: &str) -> Option<Self> {
        (is_age(text) || is_time(text)).then(|| Self(text.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One to three numbers, each with `h`, `m` or `s`.
fn is_age(text: &str) -> bool {
    let parts: Vec<&str> = text.split_inclusive(['h', 'm', 's']).collect();
    (1..=3).contains(&parts.len())
        && parts.iter().all(|part| {
            part.strip_suffix(['h', 'm', 's']).is_some_and(|number| {
                (1..=7).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit())
            })
        })
}

/// `YYYY-MM-DDTHH:MM:SS`, maybe a fraction, then `Z` or `+HH:MM`.
fn is_time(text: &str) -> bool {
    // `0` stands for a digit, everything else for itself.
    fn fits(text: &[u8], like: &str) -> bool {
        text.len() == like.len()
            && text.iter().zip(like.bytes()).all(|(c, like)| match like {
                b'0' => c.is_ascii_digit(),
                like => *c == like,
            })
    }
    let Some((head, mut rest)) = text.as_bytes().split_at_checked(19) else {
        return false;
    };
    if !fits(head, "0000-00-00T00:00:00") {
        return false;
    }
    if let Some(fraction) = rest.strip_prefix(b".") {
        let digits = fraction.iter().take_while(|c| c.is_ascii_digit()).count();
        if !(1..=9).contains(&digits) {
            return false;
        }
        rest = &fraction[digits..];
    }
    let two = |at: usize| (head[at] - b'0') * 10 + head[at + 1] - b'0';
    (1..=12).contains(&two(5))
        && (1..=31).contains(&two(8))
        && two(11) < 24
        && two(14) < 60
        && two(17) < 61
        && (rest == b"Z" || fits(rest, "+00:00") || fits(rest, "-00:00"))
}

/// The last lines of a log, once: never `--follow`.
pub fn log_command(id: &ContainerId, tail: usize, since: Option<&LogSince>) -> String {
    let since = since.map_or_else(String::new, |since| format!("--since {} ", since.as_str()));
    format!(
        "docker logs --timestamps --tail {tail} {since}{id}",
        id = id.as_str()
    )
}

/// The two outputs of `docker logs` as one log, in the order of their times.
pub fn merge_log(stdout: &[u8], stderr: &[u8]) -> Vec<LogLine> {
    let mut lines = Vec::new();
    for output in [stdout, stderr] {
        let mut reader = LogReader::default();
        let mut time = String::new();
        let mut part = reader.push(output);
        part.extend(reader.finish());
        for line in part {
            // A line without a time stays behind the one before it.
            if let Some(stamp) = &line.stamp {
                time = exact(stamp);
            }
            lines.push((time.clone(), line));
        }
    }
    lines.sort_by(|a, b| a.0.cmp(&b.0));
    lines.into_iter().map(|(_, line)| line).collect()
}

/// A log read once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogTail {
    pub lines: Vec<LogLine>,
    /// Docker said more than was taken.
    pub truncated: bool,
}

/// Follows a log. Without a pseudo-terminal the server does not end a command
/// whose channel is closed, so a second process waits for the end of the input
/// and then ends `docker logs`.
fn follow_command(id: &ContainerId, since: Option<&str>) -> String {
    let since = since
        .filter(|since| is_stamp(since))
        .map_or_else(String::new, |since| format!("--since \"{since}\" "));
    format!(
        "sh -c 'docker logs --follow --timestamps --tail {LOG_TAIL} {since}\"{id}\" 2>&1 & p=$!; \
         exec 3<&0; {{ cat <&3; kill $p; }} >/dev/null 2>&1 & wait $p'",
        id = id.as_str()
    )
}

/// A text of one line without anything a screen would obey: escape sequences,
/// control characters and marks that turn the direction of writing.
pub fn clean_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(LOG_LINE * 4));
    let mut count = 0;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if count >= LOG_LINE {
            out.push('…');
            break;
        }
        match c {
            '\t' => {
                let wide = TAB - count % TAB;
                out.extend(std::iter::repeat_n(' ', wide));
                count += wide;
            }
            '\u{1b}' => match chars.next() {
                // Colours and moves: up to the letter that ends it.
                Some('[') => {
                    chars.find(|c| ('@'..='~').contains(c));
                }
                // Titles, the clipboard, links: up to BEL or `ESC \`.
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || c == '\u{9c}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                // A choice of a character set takes one more.
                Some('(' | ')' | '*' | '+' | '#' | '%') => {
                    chars.next();
                }
                _ => {}
            },
            c if c.is_control() => {}
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' => {}
            c => {
                out.push(c);
                count += 1;
            }
        }
    }
    out
}

/// One line of a container's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    /// When Docker got it; docker's own words come without one.
    pub stamp: Option<String>,
    pub text: String,
}

/// The same time written with all nine digits of the second, to compare.
fn exact(stamp: &str) -> String {
    let Some((whole, rest)) = stamp.split_at_checked(19) else {
        return stamp.to_string();
    };
    let (fraction, zone) = match rest.strip_prefix('.') {
        Some(rest) => {
            let end = rest.find(|c: char| !c.is_ascii_digit());
            rest.split_at(end.unwrap_or(rest.len()))
        }
        None => ("", rest),
    };
    format!("{whole}.{fraction:0<9}{zone}")
}

/// Cuts the stream of a log into clean lines, and drops what was already seen
/// when the log is read again from the last time.
#[derive(Debug, Default)]
pub struct LogReader {
    /// The line whose end has not come.
    open: Vec<u8>,
    /// The time of the last line, and how many lines had exactly that time.
    last: Option<(String, usize)>,
    /// Lines of that time still to drop after [`LogReader::resume`].
    seen: usize,
    resumed: bool,
}

impl LogReader {
    /// Takes what came; gives the lines that ended.
    pub fn push(&mut self, mut data: &[u8]) -> Vec<LogLine> {
        let mut lines = Vec::new();
        while let Some(end) = data.iter().position(|b| *b == b'\n') {
            self.keep(&data[..end]);
            data = &data[end + 1..];
            lines.extend(self.take());
        }
        self.keep(data);
        lines
    }

    /// The last line as it is, when the stream has ended.
    pub fn finish(&mut self) -> Option<LogLine> {
        match self.open.is_empty() {
            true => None,
            false => self.take(),
        }
    }

    /// A program that never ends its line must not fill the memory.
    fn keep(&mut self, data: &[u8]) {
        let room = (LOG_LINE * 4 + 64).saturating_sub(self.open.len());
        self.open.extend_from_slice(&data[..data.len().min(room)]);
    }

    fn take(&mut self) -> Option<LogLine> {
        let raw = std::mem::take(&mut self.open);
        let raw = String::from_utf8_lossy(&raw);
        let raw = raw.trim_end_matches('\r');
        let (stamp, text) = match raw.split_once(' ') {
            Some((first, rest)) if is_stamp(first) => (Some(first.to_string()), rest),
            None if is_stamp(raw) => (Some(raw.to_string()), ""),
            _ => (None, raw),
        };
        // A progress bar draws over itself: only the last drawing stays.
        let text = text.rsplit('\r').next().unwrap_or_default();
        if let Some(stamp) = &stamp {
            let now = exact(stamp);
            if self.resumed
                && let Some((last, count)) = &self.last
            {
                if now < exact(last) {
                    return None;
                }
                if now == exact(last) && self.seen < *count {
                    self.seen += 1;
                    return None;
                }
            }
            match &mut self.last {
                Some((last, count)) if exact(last) == now => *count += 1,
                _ => {
                    self.last = Some((stamp.clone(), 1));
                    self.seen = 0;
                    self.resumed = false;
                }
            }
            // Past the lines of the last time everything is new.
            if self.resumed {
                self.seen += 1;
            }
        }
        Some(LogLine {
            stamp,
            text: clean_text(text),
        })
    }

    /// The log is about to be read again: gives the time to read from.
    pub fn resume(&mut self) -> Option<String> {
        self.open.clear();
        self.seen = 0;
        self.resumed = self.last.is_some();
        self.last.as_ref().map(|(stamp, _)| stamp.clone())
    }
}

fn field<'a>(value: &'a Value, names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|name| match value.get(name)? {
        Value::String(text) => Some(text.as_str()),
        Value::Array(list) => list.first()?.as_str(),
        _ => None,
    })
}

/// The objects of the output: one a line, or one array of them.
fn objects(output: &str) -> Vec<Value> {
    if output.trim_start().starts_with('[')
        && let Ok(Value::Array(list)) = serde_json::from_str(output.trim())
    {
        return list;
    }
    output
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok())
        .filter(Value::is_object)
        .collect()
}

const PROJECT: &str = "com.docker.compose.project";

fn project(labels: Option<&Value>) -> Option<String> {
    let name = match labels? {
        // `a=1,b=2`. A project's name holds no commas.
        Value::String(text) => text.split(',').find_map(|label| {
            let (name, value) = label.split_once('=')?;
            (name == PROJECT).then_some(value)
        })?,
        Value::Object(map) => map.get(PROJECT)?.as_str()?,
        _ => return None,
    };
    Some(clean_text(name)).filter(|name| !name.is_empty())
}

/// `Exited (137) 2 hours ago`.
fn exit_code(status: &str) -> Option<i32> {
    status.split_once('(')?.1.split_once(')')?.0.parse().ok()
}

/// `Up 3 days`, `Up About an hour`, `Up Less than a second (healthy)`.
fn up(status: &str) -> Option<(u32, Unit)> {
    let rest = status.strip_prefix("Up ")?;
    let rest = rest.split('(').next()?.trim();
    let mut words = rest.split_whitespace().rev();
    let unit = match words.next()?.trim_end_matches('s') {
        "second" => Unit::Second,
        "minute" => Unit::Minute,
        "hour" => Unit::Hour,
        "day" => Unit::Day,
        "week" => Unit::Week,
        "month" => Unit::Month,
        "year" => Unit::Year,
        _ => return None,
    };
    // "About a minute", "About an hour", "Less than a second".
    let count = match words.next()? {
        "a" | "an" => 1,
        number => number.parse().ok()?,
    };
    Some((count, unit))
}

/// `Up 3 days (healthy)`, `Up 2 seconds (health: starting)`.
fn health(status: &str) -> Option<&'static str> {
    ["healthy", "unhealthy", "starting"]
        .into_iter()
        .find(|word| {
            let marked = match *word {
                "starting" => "(health: starting)".to_string(),
                word => format!("({word})"),
            };
            status.contains(&marked)
        })
}

fn state(state: Option<&str>, status: &str) -> ContainerState {
    use ContainerState::*;
    let word = match state {
        Some(state) if !state.is_empty() => state.to_ascii_lowercase(),
        // Old versions say it only in the status.
        _ => match status.split_whitespace().next().unwrap_or_default() {
            "Up" if status.contains("(Paused)") => "paused".into(),
            "Up" => "running".into(),
            "Removal" => "removing".into(),
            other => other.to_ascii_lowercase(),
        },
    };
    match word.as_str() {
        "running" | "up" => Running,
        "restarting" => Restarting,
        "paused" => Paused,
        "created" | "configured" | "initialized" => Created,
        "exited" | "stopped" => Exited,
        "removing" => Removing,
        "dead" => Dead,
        _ => Unknown,
    }
}

fn container(value: &Value) -> Option<Container> {
    let id = ContainerId::new(field(value, &["ID", "Id"])?)?;
    let status = field(value, &["Status"]).unwrap_or_default();
    let name = field(value, &["Names", "Name"]).unwrap_or_default();
    // Links give more names, after commas.
    let name = clean_text(name.split(',').next().unwrap_or_default());
    let name = name.trim_start_matches('/');
    let name = match name.is_empty() {
        true => id.as_str()[..12].to_string(),
        false => name.to_string(),
    };
    let state = state(field(value, &["State"]), status);
    Some(Container {
        image: clean_text(field(value, &["Image"]).unwrap_or_default()),
        unhealthy: status.contains("(unhealthy)"),
        health: health(status),
        ports: clean_text(field(value, &["Ports"]).unwrap_or_default()),
        exit_code: match state {
            ContainerState::Exited | ContainerState::Restarting | ContainerState::Dead => {
                exit_code(status)
            }
            _ => None,
        },
        up: (state == ContainerState::Running)
            .then(|| up(status))
            .flatten(),
        project: project(value.get("Labels")),
        id,
        name,
        state,
    })
}

impl Container {
    /// What the state is called; nothing for one that just works.
    pub fn state_word(&self) -> Option<&'static str> {
        use ContainerState::*;
        Some(match self.state {
            Running if self.unhealthy => t!("нездоров"),
            Running => return None,
            Restarting => t!("перезапускается"),
            Paused => t!("на паузе"),
            Created => t!("создан"),
            Exited => t!("остановлен"),
            Removing => t!("удаляется"),
            Dead => t!("сломан"),
            Unknown => t!("состояние неизвестно"),
        })
    }

    /// The state in a sentence: "перезапускается, код 1".
    pub fn state_text(&self) -> String {
        let word = match (self.state, self.up) {
            (ContainerState::Running, up) => {
                let text = match up {
                    Some(up) => t!("работает {time}", time = lasts(up)),
                    None => t!("работает").to_string(),
                };
                match self.unhealthy {
                    true => t!("{state}, нездоров", state = text),
                    false => text,
                }
            }
            _ => self.state_word().unwrap_or_default().to_string(),
        };
        match self.exit_code {
            Some(code) if code != 0 => t!("{state}, код {code}", state = word, code = code),
            _ => word,
        }
    }
}

fn lasts((count, unit): (u32, Unit)) -> String {
    let count = count as u64;
    match unit {
        Unit::Second => plural!(count, "секунду", "секунды", "секунд"),
        Unit::Minute => plural!(count, "минуту", "минуты", "минут"),
        Unit::Hour => plural!(count, "час", "часа", "часов"),
        Unit::Day => plural!(count, "день", "дня", "дней"),
        Unit::Week => plural!(count, "неделю", "недели", "недель"),
        Unit::Month => plural!(count, "месяц", "месяца", "месяцев"),
        Unit::Year => plural!(count, "год", "года", "лет"),
    }
}

/// The answer of `docker ps`. What cannot be read is left out.
pub fn parse_containers(output: &str) -> Vec<Container> {
    objects(output).iter().filter_map(container).collect()
}

/// `24.5MiB`, `1.2 GB`, `512B`.
fn bytes(text: &str) -> Option<u64> {
    let text = text.trim();
    let at = text.find(|c: char| c.is_ascii_alphabetic())?;
    let number: f64 = text[..at].trim().parse().ok()?;
    let scale: f64 = match text[at..].trim() {
        "B" => 1.,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        "KiB" => 1024.,
        "MiB" => 1024. * 1024.,
        "GiB" => 1024. * 1024. * 1024.,
        "TiB" => 1024. * 1024. * 1024. * 1024.,
        _ => return None,
    };
    (number >= 0.).then_some((number * scale) as u64)
}

/// The answer of `docker stats`, by the id it gave: full, or its beginning.
pub fn parse_usage(output: &str) -> HashMap<String, Usage> {
    objects(output)
        .iter()
        .filter_map(|value| {
            let id = field(value, &["ID", "Id", "Container"])?;
            let cpu = field(value, &["CPUPerc", "CPU"])
                .and_then(|text| text.trim().strip_suffix('%')?.parse::<f32>().ok())
                .filter(|cpu| cpu.is_finite() && *cpu >= 0.);
            let memory = field(value, &["MemUsage"])
                .and_then(|text| bytes(text.split('/').next().unwrap_or_default()));
            Some((id.to_string(), Usage { cpu, memory }))
        })
        .collect()
}

/// What an unsuccessful `docker` command says about the server.
pub fn diagnose(code: Option<u32>, output: &str) -> DockerError {
    let lower = output.to_lowercase();
    let has = |words: &str| lower.contains(words);
    if code == Some(127)
        || has("docker: command not found")
        || has("docker: not found")
        || has("unknown command: docker")
    {
        return DockerError::NotInstalled;
    }
    if has("permission denied") && (has("docker daemon") || has("docker.sock") || has("docker api"))
    {
        return DockerError::Denied;
    }
    if has("cannot connect to the docker daemon")
        || has("is the docker daemon running")
        || has("failed to connect to the docker api")
    {
        return DockerError::Down;
    }
    let said: Vec<String> = output
        .lines()
        .map(|line| clean_text(line.trim()))
        .filter(|line| !line.is_empty())
        .take(8)
        .collect();
    DockerError::Failed(match said.is_empty() {
        true => match code {
            Some(code) => t!("команда docker завершилась с кодом {code}", code = code),
            None => t!("команда docker прервана").to_string(),
        },
        false => said.join("\n"),
    })
}

/// Containers by the project of Compose, by name; those without one come last.
pub fn group(containers: &[Container]) -> Vec<(Option<&str>, Vec<&Container>)> {
    let mut sorted: Vec<&Container> = containers.iter().collect();
    sorted.sort_by(|a, b| {
        let key = |c: &&Container| (c.project.is_none(), c.project.clone(), c.name.clone());
        key(a).cmp(&key(b))
    });
    let mut groups: Vec<(Option<&str>, Vec<&Container>)> = Vec::new();
    for container in sorted {
        let project = container.project.as_deref();
        match groups.last_mut() {
            Some((last, list)) if *last == project => list.push(container),
            _ => groups.push((project, vec![container])),
        }
    }
    groups
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FollowEvent {
    /// Both outputs of the container, as they came.
    Data(Vec<u8>),
    /// Always the last one. `lost` means the connection is gone.
    End {
        code: Option<u32>,
        lost: Option<SshError>,
    },
}

/// A followed log. Dropping it closes the channel, which ends `docker logs`
/// on the server.
pub struct Follow {
    pub events: Events<FollowEvent>,
    _stop: watch::Sender<()>,
}

const CHUNK: usize = 32 * 1024;
const QUEUE: usize = 16;

async fn start_follow(session: Session, command: String) -> Result<Follow, SshError> {
    let mut channel = session.open_channel().await?;
    channel
        .exec(true, command)
        .await
        .map_err(|error| session.fail(error))?;
    let (events_tx, events_rx) = mpsc::channel(QUEUE);
    let (stop_tx, mut stop_rx) = watch::channel(());
    runtime().spawn(async move {
        let life = session.inner.life.clone();
        let mut code = None;
        let mut ended = false;
        let read = async {
            loop {
                let data = match channel.wait().await {
                    Some(ChannelMsg::Data { data }) => data,
                    Some(ChannelMsg::ExtendedData { data, .. }) => data,
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        code = Some(exit_status);
                        continue;
                    }
                    Some(ChannelMsg::Eof) => {
                        ended = true;
                        continue;
                    }
                    Some(ChannelMsg::Failure) => return,
                    Some(ChannelMsg::Close) => {
                        ended = true;
                        return;
                    }
                    None => return,
                    Some(_) => continue,
                };
                for chunk in data.chunks(CHUNK) {
                    // Waiting here holds the server back.
                    let event = FollowEvent::Data(chunk.to_vec());
                    if events_tx.send(event).await.is_err() {
                        return;
                    }
                }
            }
        };
        let stopped = tokio::select! {
            biased;
            _ = stop_rx.changed() => true,
            _ = life.wait_closed() => false,
            _ = read => false,
        };
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            let _ = channel.eof().await;
            let _ = channel.close().await;
        })
        .await;
        if stopped {
            return;
        }
        // A lost connection drops the channel a moment before it is reported.
        if !ended && code.is_none() {
            let _ = tokio::time::timeout(Duration::from_millis(500), life.wait_closed()).await;
        }
        let lost = life
            .closed()
            .map(|how| how.err().unwrap_or_else(SshError::closed));
        drop(session);
        let _ = events_tx.send(FollowEvent::End { code, lost }).await;
    });
    Ok(Follow {
        events: Events::bounded(events_rx),
        _stop: stop_tx,
    })
}

async fn ask(
    session: &Session,
    command: &str,
    timeout: Duration,
) -> Result<Result<String, DockerError>, SshError> {
    let options = ExecOptions {
        timeout,
        max_output: 4 * 1024 * 1024,
        ..ExecOptions::default()
    };
    let output = exec(session, command, options).await?;
    if output.success() {
        return Ok(Ok(output.stdout_text()));
    }
    let said = match output.stderr.is_empty() {
        true => output.stdout_text(),
        false => output.stderr_text(),
    };
    Ok(Err(diagnose(output.exit_code, &said)))
}

impl Session {
    /// Every container of the server, running or not.
    pub fn containers(&self) -> Task<Result<Vec<Container>, DockerError>> {
        let session = self.clone();
        Task::spawn(async move {
            let answer = ask(&session, LIST, Duration::from_secs(20)).await?;
            Ok(answer.map(|output| parse_containers(&output)))
        })
    }

    /// What the running containers take. Slow: Docker measures for a second.
    pub fn container_usage(&self) -> Task<Result<HashMap<String, Usage>, DockerError>> {
        let session = self.clone();
        Task::spawn(async move {
            let answer = ask(&session, STATS, Duration::from_secs(30)).await?;
            Ok(answer.map(|output| parse_usage(&output)))
        })
    }

    /// The server's version of Docker: whether this user may use it.
    pub fn docker_version(&self) -> Task<Result<String, DockerError>> {
        let session = self.clone();
        Task::spawn(async move {
            let answer = ask(&session, VERSION, Duration::from_secs(20)).await?;
            Ok(answer.map(|output| clean_text(output.trim())))
        })
    }

    /// Runs a command of [`log_command`].
    pub fn container_log(&self, command: String) -> Task<Result<LogTail, DockerError>> {
        let session = self.clone();
        Task::spawn(async move {
            let options = ExecOptions {
                timeout: Duration::from_secs(30),
                max_output: 8 * 1024 * 1024,
                ..ExecOptions::default()
            };
            let output = exec(&session, &command, options).await?;
            if !output.success() && !output.truncated {
                return Ok(Err(diagnose(output.exit_code, &output.stderr_text())));
            }
            Ok(Ok(LogTail {
                lines: merge_log(&output.stdout, &output.stderr),
                truncated: output.truncated,
            }))
        })
    }

    pub fn container_action(
        &self,
        action: DockerAction,
        id: &ContainerId,
    ) -> Task<Result<(), DockerError>> {
        let session = self.clone();
        let command = action.command(id);
        Task::spawn(async move {
            let answer = ask(&session, &command, Duration::from_secs(90)).await?;
            Ok(answer.map(drop))
        })
    }

    /// A shell inside a container, on a PTY of this connection. A server that
    /// will not run the command gets nothing else: the shell of the server
    /// would pass for the container's.
    pub fn open_container_shell(&self, size: PtySize, id: &ContainerId) -> Task<Shell> {
        let session = self.clone();
        let command = exec_command(id);
        Task::spawn(async move { open_shell(session, size, Some(command), false).await })
    }

    /// The last [`LOG_TAIL`] lines of a container's log and what comes after;
    /// with `since` only from that time on.
    pub fn follow_container(&self, id: &ContainerId, since: Option<&str>) -> Task<Follow> {
        let session = self.clone();
        let command = follow_command(id, since);
        Task::spawn(start_follow(session, command))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "3f2a9c1b7d4e8f0a1b2c3d4e5f60718293a4b5c6d7e8f9012345678901234567";

    fn line(fields: &str) -> String {
        format!("{{\"ID\":\"{ID}\"{fields}}}\n")
    }

    #[test]
    fn reads_the_list_of_today() {
        let output = line(
            r#","Names":"shop-api","Image":"shop/api:2.4","State":"running","Status":"Up 3 days (healthy)","Labels":"a=1,com.docker.compose.project=shop,com.docker.compose.depends_on=db:x:false,redis:y:true""#,
        );
        let [one] = &parse_containers(&output)[..] else {
            panic!("one container");
        };
        assert_eq!(one.name, "shop-api");
        assert_eq!(one.state, ContainerState::Running);
        assert_eq!(one.project.as_deref(), Some("shop"));
        assert_eq!(one.up, Some((3, Unit::Day)));
        assert!(!one.unhealthy);
    }

    #[test]
    fn makes_do_with_missing_and_strange_fields() {
        // An old version has no State; links give two names.
        let old = line(r#","Names":"web,other/link","Status":"Exited (137) 2 hours ago""#);
        let one = &parse_containers(&old)[0];
        assert_eq!(
            (one.name.as_str(), one.state, one.exit_code),
            ("web", ContainerState::Exited, Some(137))
        );
        assert_eq!((one.image.as_str(), &one.project), ("", &None));
        // Another tool: an array of names, labels as a map, a new state.
        let other = format!(
            r#"[{{"Id":"{ID}","Names":["/a b"],"State":"hibernating","Labels":{{"com.docker.compose.project":"p"}},"Status":null,"Extra":[1]}}]"#
        );
        let one = &parse_containers(&other)[0];
        assert_eq!(
            (one.name.as_str(), one.state, one.project.as_deref()),
            ("a b", ContainerState::Unknown, Some("p"))
        );
        // Nothing but an id; a name that would command a screen.
        assert_eq!(parse_containers(&line(""))[0].name, "3f2a9c1b7d4e");
        let odd =
            line(r#","Names":"x\u001b]0;t\u0007y\u202e","Status":"Up About an hour (unhealthy)""#);
        let one = &parse_containers(&odd)[0];
        assert_eq!((one.name.as_str(), one.unhealthy), ("xy", true));
        assert_eq!(one.up, Some((1, Unit::Hour)));
        // Not ours, not JSON, an id that is not one.
        let bad = "WARNING: something\n{broken\n{\"ID\":\"abc; rm -rf /\"}\n[1]\n";
        assert!(parse_containers(bad).is_empty());
        assert!(parse_containers("").is_empty());
    }

    #[test]
    fn states_of_old_versions() {
        use ContainerState::*;
        for (status, wanted) in [
            ("Up 5 seconds", Running),
            ("Up 2 hours (Paused)", Paused),
            ("Restarting (1) 5 seconds ago", Restarting),
            ("Created", Created),
            ("Dead", Dead),
            ("Removal In Progress", Removing),
            ("", Unknown),
        ] {
            assert_eq!(state(None, status), wanted, "{status}");
        }
        assert_eq!(up("Up Less than a second"), Some((1, Unit::Second)));
        assert_eq!(up("Up 2 weeks"), Some((2, Unit::Week)));
        assert_eq!(up("Up whenever"), None);
    }

    #[test]
    fn reads_sizes_and_stats() {
        assert_eq!(bytes("24.5MiB"), Some(25_690_112));
        assert_eq!(bytes("1.5 GB"), Some(1_500_000_000));
        assert_eq!(bytes("512B"), Some(512));
        assert_eq!(bytes("--"), None);
        assert_eq!(bytes("12 XB"), None);
        let output = format!(
            "{{\"ID\":\"{ID}\",\"CPUPerc\":\"12.40%\",\"MemUsage\":\"310MiB / 7.6GiB\"}}\n\
             {{\"Container\":\"abc\",\"CPUPerc\":\"--\",\"MemUsage\":\"-- / --\"}}\nnoise\n"
        );
        let usage = parse_usage(&output);
        assert_eq!(usage[ID].cpu, Some(12.4));
        assert_eq!(usage[ID].memory, Some(310 * 1024 * 1024));
        assert_eq!(usage["abc"], Usage::default());
    }

    #[test]
    fn errors_are_told_apart() {
        use DockerError::*;
        assert_eq!(
            diagnose(Some(127), "sh: 1: docker: not found"),
            NotInstalled
        );
        assert_eq!(diagnose(Some(127), ""), NotInstalled);
        for denied in [
            "permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock: connect: permission denied",
            "permission denied while trying to connect to the docker API at unix:///var/run/docker.sock",
        ] {
            assert_eq!(diagnose(Some(1), denied), Denied, "{denied}");
        }
        for down in [
            "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
            "failed to connect to the docker API at unix:///var/run/docker.sock; check if the path is correct",
        ] {
            assert_eq!(diagnose(Some(1), down), Down, "{down}");
        }
        let said = "Error response from daemon: \u{1b}[31mport is already allocated";
        assert_eq!(
            diagnose(Some(1), said),
            Failed("Error response from daemon: port is already allocated".into())
        );
        assert!(matches!(diagnose(Some(2), ""), Failed(text) if text.contains('2')));
    }

    #[test]
    fn groups_by_project_with_the_rest_last() {
        let list: Vec<Container> = [
            ("z", None),
            ("web", Some("shop")),
            ("db", Some("shop")),
            ("a", Some("blog")),
        ]
        .iter()
        .map(|(name, project)| {
            let mut one = parse_containers(&line("")).remove(0);
            one.name = name.to_string();
            one.project = project.map(str::to_string);
            one
        })
        .collect();
        let found: Vec<(Option<&str>, Vec<&str>)> = group(&list)
            .into_iter()
            .map(|(p, l)| (p, l.iter().map(|c| c.name.as_str()).collect()))
            .collect();
        assert_eq!(
            found,
            [
                (Some("blog"), vec!["a"]),
                (Some("shop"), vec!["db", "web"]),
                (None, vec!["z"])
            ]
        );
    }

    #[test]
    fn commands_hold_only_checked_words() {
        assert!(ContainerId::new("abc").is_none());
        assert!(ContainerId::new(&format!("{}'", &ID[1..])).is_none());
        let id = ContainerId::new(ID).unwrap();
        assert_eq!(DockerAction::Stop.command(&id), format!("docker stop {ID}"));
        let plain = follow_command(&id, None);
        assert!(plain.starts_with("sh -c 'docker logs --follow --timestamps --tail 500 \""));
        let since = follow_command(&id, Some("2026-01-02T10:00:00.5Z"));
        assert!(since.contains("--since \"2026-01-02T10:00:00.5Z\" "));
        // A time that is not one never reaches the shell.
        assert_eq!(
            follow_command(&id, Some("2026-01-02T10:00:00Z'; reboot")),
            plain
        );
    }

    #[test]
    fn a_shell_of_a_container_holds_only_the_checked_id() {
        let id = ContainerId::new(ID).unwrap();
        assert_eq!(
            exec_command(&id),
            format!(
                "docker exec -it {ID} sh -c 'command -v bash >/dev/null 2>&1 && exec bash || exec sh'"
            )
        );
    }

    #[test]
    fn why_there_was_no_shell_is_read_from_dockers_words() {
        use ExecFailure::*;
        for (code, said, wanted) in [
            (
                126,
                "OCI runtime exec failed: exec failed: unable to start container process: exec: \"sh\": executable file not found in $PATH: unknown\r\n",
                NoShell,
            ),
            (
                1,
                "Error response from daemon: No such container: abc",
                Gone,
            ),
            (
                1,
                "Error response from daemon: container abc is not running",
                NotRunning,
            ),
            (
                1,
                "Error response from daemon: Container abc is paused, unpause the container before exec",
                NotRunning,
            ),
            (
                1,
                "permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock",
                Docker(DockerError::Denied),
            ),
            (
                127,
                "sh: 1: docker: not found",
                Docker(DockerError::NotInstalled),
            ),
            (
                127,
                "bash: line 1: docker: command not found",
                Docker(DockerError::NotInstalled),
            ),
            (
                127,
                "sh: docker: not found",
                Docker(DockerError::NotInstalled),
            ),
        ] {
            assert_eq!(exec_failure(Some(code), said), Some(wanted), "{said}");
        }
        // A shell that was in and left with an error of its own.
        for said in ["/app # nope\nsh: nope: not found\n", "root@1:/# exit\n", ""] {
            assert_eq!(exec_failure(Some(127), said), None, "{said}");
        }
        assert_eq!(exec_failure(Some(0), "Error response from daemon: x"), None);
    }

    #[test]
    fn a_log_cannot_command_anything() {
        for (dirty, clean) in [
            ("\u{1b}[31mred\u{1b}[0m", "red"),
            ("a\u{1b}]52;c;aGk=\u{7}b", "ab"),
            ("a\u{1b}]0;title\u{1b}\\b", "ab"),
            ("a\u{1b}Pq#0\u{1b}\\b\u{1b}c\u{1b}(0d", "abd"),
            ("x\u{9b}2Jy\u{0}\u{8}\u{7f}", "x2Jy"),
            ("a\u{202e}b\u{2066}c", "abc"),
            ("a\tb", "a       b"),
            ("unfinished \u{1b}]0;x", "unfinished "),
        ] {
            assert_eq!(clean_text(dirty), clean, "{dirty:?}");
        }
        assert_eq!(clean_text(&"я".repeat(9000)).chars().count(), LOG_LINE + 1);
    }

    fn texts(lines: Vec<LogLine>) -> Vec<String> {
        lines.into_iter().map(|line| line.text).collect()
    }

    #[test]
    fn lines_are_cut_and_capped() {
        let mut reader = LogReader::default();
        assert!(reader.push(b"2026-01-02T10:00:00.1Z on").is_empty());
        let lines = reader.push(b"e\r\nError response\n10%\r55%\r100%\n");
        assert_eq!(lines[0].stamp.as_deref(), Some("2026-01-02T10:00:00.1Z"));
        assert_eq!(texts(lines), ["one", "Error response", "100%"]);
        // Megabytes without the end of a line.
        for _ in 0..100 {
            assert!(reader.push(&[b'x'; 32 * 1024]).is_empty());
        }
        assert!(reader.open.len() <= LOG_LINE * 4 + 64);
        assert_eq!(reader.finish().unwrap().text.chars().count(), LOG_LINE + 1);
        assert_eq!(reader.finish(), None);
    }

    #[test]
    fn reading_again_repeats_nothing() {
        let mut reader = LogReader::default();
        let at = |second: &str, text: &str| format!("2026-01-02T10:00:{second}Z {text}\n");
        let first = [at("01", "a"), at("02.5", "b"), at("02.500000000", "c")].concat();
        assert_eq!(texts(reader.push(first.as_bytes())), ["a", "b", "c"]);
        assert_eq!(reader.resume().as_deref(), Some("2026-01-02T10:00:02.5Z"));
        // Docker gives the lines of that time again, and one more of it.
        let again = [
            at("01", "a"),
            at("02.5", "b"),
            at("02.5", "c"),
            at("02.5", "d"),
            at("03", "e"),
        ]
        .concat();
        assert_eq!(texts(reader.push(again.as_bytes())), ["d", "e"]);
        // And once more, from the new last time.
        reader.resume();
        let third = [at("03", "e"), at("04", "f")].concat();
        assert_eq!(texts(reader.push(third.as_bytes())), ["f"]);
    }
}
