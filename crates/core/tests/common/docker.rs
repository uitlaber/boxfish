//! An invented Docker for the test server: containers in memory and the few
//! commands Boxfish runs. Nothing here talks to a real one.

use russh::ChannelMsg;
use russh::server::Msg;
use russh::{Channel, ChannelReadHalf};
use std::sync::Mutex;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    #[default]
    Ok,
    /// No `docker` command.
    Missing,
    /// No rights for the socket.
    Denied,
    /// The daemon does not run.
    Down,
}

#[derive(Clone, Debug)]
pub struct Fake {
    pub id: String,
    pub name: String,
    pub image: String,
    pub project: Option<String>,
    /// As `docker ps` says it: `running`, `exited`, `restarting`.
    pub state: String,
    pub status: String,
    pub cpu: String,
    pub memory: String,
    pub ports: String,
    /// Times of `--timestamps` and lines.
    pub log: Vec<(String, String)>,
    /// An image such as a distroless one: nothing to run inside.
    pub bare: bool,
}

#[derive(Default)]
pub struct Docker {
    pub mode: Mode,
    pub containers: Vec<Fake>,
    /// Every `docker` command that came.
    pub commands: Vec<String>,
    /// How many times the list was asked for.
    pub listed: usize,
    /// Logs being followed right now.
    pub followers: usize,
    /// Shells inside containers that are open.
    pub shells: usize,
    /// Lines they were given, each with the name of its container.
    pub typed: Vec<(String, String)>,
    /// Sizes that came while a shell inside a container was open.
    pub resized: Vec<(u32, u32)>,
    /// How long `docker stats` takes.
    pub stats_delay: Duration,
    /// The next action fails with these words.
    pub fail_action: Option<String>,
    /// After the next action, once the list was asked for this many times,
    /// the container falls over.
    pub falls_after: Option<usize>,
    /// The next container that is started ends at once with this code.
    pub ends_with: Option<u32>,
    /// The container that will fall, and how many lists are left.
    falling: Option<(String, usize)>,
    /// Seconds after 14:31:00 of the next line.
    clock: u64,
    /// Ids handed out.
    ids: u64,
}

impl Docker {
    pub fn add(&mut self, name: &str, image: &str, project: Option<&str>) -> &mut Fake {
        self.ids += 1;
        self.containers.push(Fake {
            id: format!("{:064x}", 0xb0f1_5000_u64 + self.ids),
            name: name.into(),
            image: image.into(),
            project: project.map(Into::into),
            state: "running".into(),
            status: "Up 3 days".into(),
            cpu: "1.00%".into(),
            memory: "24MiB / 7.6GiB".into(),
            ports: String::new(),
            log: Vec::new(),
            bare: false,
        });
        self.containers.last_mut().expect("just added")
    }

    pub fn get(&mut self, name: &str) -> &mut Fake {
        self.containers
            .iter_mut()
            .find(|c| c.name == name)
            .expect("a container of this name")
    }

    pub fn remove(&mut self, name: &str) {
        self.containers.retain(|c| c.name != name);
    }

    /// The same name, made anew: another id.
    pub fn recreate(&mut self, name: &str) {
        let old = self.get(name).clone();
        self.remove(name);
        self.add(name, &old.image, old.project.as_deref()).log = old.log;
    }

    pub fn set_state(&mut self, name: &str, state: &str, status: &str) {
        let one = self.get(name);
        one.state = state.into();
        one.status = status.into();
    }

    /// Adds a line to a log with the next time.
    pub fn say(&mut self, name: &str, text: &str) {
        self.clock += 1;
        let at = 14 * 3600 + 31 * 60 + self.clock;
        let stamp = format!(
            "2026-01-02T{:02}:{:02}:{:02}.000000000Z",
            at / 3600 % 24,
            at / 60 % 60,
            at % 60
        );
        if let Some(one) = self.containers.iter_mut().find(|c| c.name == name) {
            one.log.push((stamp, text.into()));
        }
    }

    /// The shop of the mockup.
    pub fn demo(&mut self) {
        let shop = Some("shop");
        self.add("shop-web", "nginx:1.27", shop);
        self.add("shop-api", "shop/api:2.4", shop).memory = "310MiB / 7.6GiB".into();
        self.get("shop-api").cpu = "12.30%".into();
        let worker = self.add("shop-worker", "shop/api:2.4", shop);
        worker.state = "restarting".into();
        worker.status = "Restarting (1) 4 seconds ago".into();
        let db = self.add("shop-db", "postgres:17", shop);
        db.status = "Up 12 days".into();
        db.cpu = "3.10%".into();
        db.memory = "512MiB / 7.6GiB".into();
        let old = self.add("old-report", "report:1.0", None);
        old.state = "exited".into();
        old.status = "Exited (0) 2 hours ago".into();
        for line in ["GET / 200", "GET /cart 200", "GET /favicon.ico 304"] {
            self.say("shop-web", line);
        }
        for line in [
            "GET /cart 200 18ms",
            "WARN slow query 840ms",
            "GET /cart 200 21ms",
        ] {
            self.say("shop-api", line);
        }
        for line in [
            "worker starting",
            "ERROR cannot connect to redis:6379",
            "exit code 1",
            "worker starting",
            "ERROR cannot connect to redis:6379",
        ] {
            self.say("shop-worker", line);
        }
        self.say("shop-db", "checkpoint starting: time");
        self.say("shop-db", "checkpoint complete");
        self.say("old-report", "report saved");
        self.say("old-report", "exit code 0");
    }

    fn refusal(&self) -> Option<(u32, &'static str)> {
        match self.mode {
            Mode::Ok => None,
            Mode::Missing => Some((127, "sh: 1: docker: not found\n")),
            Mode::Denied => Some((
                1,
                "permission denied while trying to connect to the Docker daemon socket at \
                 unix:///var/run/docker.sock: connect: permission denied\n",
            )),
            Mode::Down => Some((
                1,
                "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the \
                 docker daemon running?\n",
            )),
        }
    }

    fn list(&self) -> String {
        self.containers
            .iter()
            .map(|c| {
                let labels = c.project.as_ref().map_or(String::new(), |p| {
                    format!("com.docker.compose.project={p},com.docker.compose.service=x")
                });
                object(&[
                    ("ID", &c.id),
                    ("Names", &c.name),
                    ("Image", &c.image),
                    ("State", &c.state),
                    ("Status", &c.status),
                    ("Labels", &labels),
                    ("Ports", &c.ports),
                ])
            })
            .collect()
    }

    fn fall(&mut self) {
        let Some((id, lists)) = self.falling.take() else {
            return;
        };
        if lists > 0 {
            self.falling = Some((id, lists - 1));
        } else if let Some(one) = self.containers.iter_mut().find(|c| c.id == id) {
            one.state = "restarting".into();
            one.status = "Restarting (137) 1 second ago".into();
        }
    }

    /// `docker logs` without `--follow`: errors come on the other output.
    fn log(&self, command: &str) -> (u32, String, String) {
        let words: Vec<&str> = command.split_whitespace().collect();
        let after = |option: &str| {
            let at = words.iter().position(|word| *word == option)?;
            words.get(at + 1).copied()
        };
        let id = words.last().copied().unwrap_or_default();
        let Some(one) = self.containers.iter().find(|c| c.id == id) else {
            let words = format!("Error response from daemon: No such container: {id}\n");
            return (1, String::new(), words);
        };
        let tail = after("--tail")
            .and_then(|n| n.parse().ok())
            .unwrap_or(usize::MAX);
        // An age such as `10m` is not acted out.
        let since = after("--since").filter(|since| since.contains('T'));
        let (mut out, mut err) = (String::new(), String::new());
        for (at, line) in &one.log[one.log.len().saturating_sub(tail)..] {
            if since.is_some_and(|since| at.as_str() < since) {
                continue;
            }
            let to = match line.starts_with("ERROR") {
                true => &mut err,
                false => &mut out,
            };
            to.push_str(&format!("{at} {line}\n"));
        }
        (0, out, err)
    }

    fn stats(&self) -> String {
        self.containers
            .iter()
            .filter(|c| c.state == "running")
            .map(|c| {
                object(&[
                    ("ID", &c.id),
                    ("Name", &c.name),
                    ("CPUPerc", &c.cpu),
                    ("MemUsage", &c.memory),
                ])
            })
            .collect()
    }

    fn action(&mut self, verb: &str, id: &str) -> (u32, String) {
        if let Some(words) = self.fail_action.take() {
            return (1, format!("{words}\n"));
        }
        let Some(one) = self.containers.iter_mut().find(|c| c.id == id) else {
            return (
                1,
                format!("Error response from daemon: No such container: {id}\n"),
            );
        };
        let ended = match verb {
            "stop" => Some(0),
            _ => self.ends_with.take(),
        };
        (one.state, one.status) = match ended {
            Some(code) => ("exited".into(), format!("Exited ({code}) 1 second ago")),
            None => ("running".into(), "Up 1 second".into()),
        };
        self.falling = self.falls_after.take().map(|lists| (id.to_string(), lists));
        (0, format!("{id}\n"))
    }
}

/// One line of `--format '{{json .}}'`. Not every crate that runs this server
/// has a JSON library.
fn object(fields: &[(&str, &str)]) -> String {
    let text = |value: &str| {
        let mut out = String::from("\"");
        for c in value.chars() {
            match c {
                '"' | '\\' => out.extend(['\\', c]),
                c if c.is_control() => out.push_str(&format!("\\u{:04x}", u32::from(c))),
                c => out.push(c),
            }
        }
        out + "\""
    };
    let fields: Vec<String> = fields
        .iter()
        .map(|(name, value)| format!("{}:{}", text(name), text(value)))
        .collect();
    format!("{{{}}}\n", fields.join(","))
}

async fn reply(channel: Channel<Msg>, code: u32, out: String, err: String) {
    if !out.is_empty() {
        let _ = channel.data_bytes(out.into_bytes()).await;
    }
    if !err.is_empty() {
        let _ = channel.extended_data_bytes(1, err.into_bytes()).await;
    }
    let _ = channel.exit_status(code).await;
    let _ = channel.eof().await;
    let _ = channel.close().await;
}

/// The word in double quotes after `before`.
fn quoted<'a>(command: &'a str, before: &str) -> Option<&'a str> {
    command.split_once(before)?.1.split('"').next()
}

async fn client_gone(mut read: ChannelReadHalf) {
    loop {
        match read.wait().await {
            Some(ChannelMsg::Eof | ChannelMsg::Close) | None => return,
            Some(_) => {}
        }
    }
}

/// `docker logs --follow`, until the container stops or the client leaves.
async fn follow(channel: Channel<Msg>, command: String, docker: &Mutex<Docker>) {
    let since = quoted(&command, "--since \"").map(str::to_string);
    let id = command
        .split("\" 2>&1")
        .next()
        .and_then(|head| head.rsplit('"').next())
        .unwrap_or_default()
        .to_string();
    let found = {
        let docker = docker.lock().unwrap();
        match docker.refusal() {
            Some((code, words)) => Err((code, words.to_string())),
            None => match docker.containers.iter().find(|c| c.id == id) {
                Some(one) => {
                    let log = one.log.iter();
                    let from = log
                        .filter(|(at, _)| since.as_ref().is_none_or(|since| at >= since))
                        .count();
                    // Where in the whole log to begin.
                    Ok(one.log.len() - from.min(500))
                }
                None => Err((
                    1,
                    format!("Error response from daemon: No such container: {id}\n"),
                )),
            },
        }
    };
    let mut next = match found {
        Ok(next) => next,
        // The command joins both outputs.
        Err((code, words)) => return reply(channel, code, words, String::new()).await,
    };
    docker.lock().unwrap().followers += 1;
    let (read, write) = channel.split();
    let send = async {
        loop {
            let (text, running) = {
                let docker = docker.lock().unwrap();
                match docker.containers.iter().find(|c| c.id == id) {
                    Some(one) => {
                        let new = one.log.get(next..).unwrap_or_default();
                        next = one.log.len();
                        let text: String = new
                            .iter()
                            .map(|(at, line)| format!("{at} {line}\n"))
                            .collect();
                        (text, one.state == "running")
                    }
                    None => (String::new(), false),
                }
            };
            if !text.is_empty() && write.data_bytes(text.into_bytes()).await.is_err() {
                return;
            }
            if !running {
                let _ = write.exit_status(0).await;
                let _ = write.eof().await;
                let _ = write.close().await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        _ = send => {}
        _ = client_gone(read) => {}
    }
    docker.lock().unwrap().followers -= 1;
}

/// `docker exec -it`: a toy shell on the terminal, until `exit` or the
/// container stops. Errors come on the terminal, as with a real one.
async fn exec_shell(channel: Channel<Msg>, id: String, docker: &Mutex<Docker>) {
    let found = {
        let docker = docker.lock().unwrap();
        match docker.refusal() {
            Some((code, words)) => Err((code, words.to_string())),
            None => match docker.containers.iter().find(|c| c.id == id) {
                None => Err((
                    1,
                    format!("Error response from daemon: No such container: {id}\n"),
                )),
                Some(one) if one.state != "running" => Err((
                    1,
                    format!("Error response from daemon: container {id} is not running\n"),
                )),
                Some(one) if one.bare => Err((
                    127,
                    "OCI runtime exec failed: exec failed: unable to start container process: \
                     exec: \"sh\": executable file not found in $PATH: unknown\n"
                        .to_string(),
                )),
                Some(one) => Ok(one.name.clone()),
            },
        }
    };
    let name = match found {
        Ok(name) => name,
        Err((code, words)) => {
            return reply(channel, code, words.replace('\n', "\r\n"), String::new()).await;
        }
    };
    docker.lock().unwrap().shells += 1;
    let prompt = format!("root@{}:/app# ", &id[id.len() - 4..]);
    let (mut read, write) = channel.split();
    let _ = write.data_bytes(prompt.clone().into_bytes()).await;
    let mut line = Vec::new();
    let code = 'shell: loop {
        let running = docker
            .lock()
            .unwrap()
            .containers
            .iter()
            .any(|c| c.id == id && c.state == "running");
        if !running {
            break Some(137);
        }
        let data = match tokio::time::timeout(Duration::from_millis(20), read.wait()).await {
            Err(_) => continue,
            Ok(Some(ChannelMsg::Data { data })) => data,
            Ok(Some(ChannelMsg::Eof | ChannelMsg::Close) | None) => break None,
            Ok(Some(ChannelMsg::WindowChange {
                col_width,
                row_height,
                ..
            })) => {
                let size = (col_width, row_height);
                docker.lock().unwrap().resized.push(size);
                continue;
            }
            Ok(Some(_)) => continue,
        };
        for byte in data.iter().copied() {
            if byte != b'\r' && byte != b'\n' {
                line.push(byte);
                let _ = write.data_bytes(vec![byte]).await;
                continue;
            }
            let text = String::from_utf8_lossy(&std::mem::take(&mut line)).into_owned();
            docker
                .lock()
                .unwrap()
                .typed
                .push((name.clone(), text.clone()));
            let answer = match text.split_once(' ').unwrap_or((&text, "")) {
                ("exit", code) => break 'shell Some(code.parse().unwrap_or(0)),
                ("", _) => String::new(),
                ("ls", _) => "config  package.json  server.js\r\n".to_string(),
                _ => format!("ran: {text}\r\n"),
            };
            let answer = format!("\r\n{answer}{prompt}");
            let _ = write.data_bytes(answer.into_bytes()).await;
        }
    };
    docker.lock().unwrap().shells -= 1;
    if let Some(code) = code {
        let _ = write.exit_status(code).await;
        let _ = write.eof().await;
    }
    let _ = write.close().await;
}

/// Answers a command that starts with `docker`, or follows a log.
pub async fn run(channel: Channel<Msg>, command: String, docker: &Mutex<Docker>) {
    docker.lock().unwrap().commands.push(command.clone());
    if command.starts_with("sh -c 'docker logs") {
        return follow(channel, command, docker).await;
    }
    if command.starts_with("docker exec -it ") {
        let id = command.split_whitespace().nth(3).unwrap_or_default();
        return exec_shell(channel, id.to_string(), docker).await;
    }
    let mut words = command.split_whitespace().skip(1);
    let verb = words.next().unwrap_or_default().to_string();
    let target = words.next().unwrap_or_default().to_string();
    let delay = {
        let mut docker = docker.lock().unwrap();
        if verb == "ps" {
            docker.listed += 1;
        }
        match verb == "stats" {
            true => docker.stats_delay,
            false => Duration::ZERO,
        }
    };
    tokio::time::sleep(delay).await;
    let (code, out, err) = {
        let mut docker = docker.lock().unwrap();
        match (docker.refusal(), verb.as_str()) {
            (Some((code, words)), _) => (code, String::new(), words.to_string()),
            (None, "ps") => {
                docker.fall();
                (0, docker.list(), String::new())
            }
            (None, "version") => (0, "27.3.1\n".to_string(), String::new()),
            (None, "logs") => docker.log(&command),
            (None, "stats") => (0, docker.stats(), String::new()),
            (None, "start" | "stop" | "restart") => match docker.action(&verb, &target) {
                (0, out) => (0, out, String::new()),
                (code, words) => (code, String::new(), words),
            },
            _ => (125, String::new(), "unknown docker command\n".to_string()),
        }
    };
    reply(channel, code, out, err).await;
}
