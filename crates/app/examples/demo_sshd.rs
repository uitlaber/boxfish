//! A toy SSH server on 127.0.0.1 for looking at Boxfish without a real host:
//! `cargo run -p boxfish --example demo_sshd -- 2222 secret`.
//!
//! Any user gets in with the given password. The shell answers a few made-up
//! commands (`logs`, `colors`, `flood N`, `exit N`) and echoes the rest.
//! Without a shell it runs `uptime` and `df -h /`, for looking at the agents.

use russh::keys::{Algorithm, PrivateKey};
use russh::server::{Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, ChannelMsg, MethodKind, MethodSet, Pty};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const OS_RELEASE: &str = "PRETTY_NAME=\"Ubuntu 24.04 LTS\"\nID=ubuntu\n";
const UPTIME: &str = " 12:04:31 up 41 days,  3:12,  1 user,  load average: 0.42, 0.37, 0.31\n";
const DF: &str =
    "Filesystem      Size  Used Avail Use% Mounted on\n/dev/sda1        40G   31G  7.1G  82% /\n";
const PROMPT: &str = "\x1b[32mdeploy@demo\x1b[0m:\x1b[34m~\x1b[0m$ ";

struct Connection {
    password: Arc<str>,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl russh::server::Handler for Connection {
    type Error = russh::Error;

    async fn auth_password(&mut self, _user: &str, password: &str) -> Result<Auth, Self::Error> {
        Ok(if password == &*self.password {
            Auth::Accept
        } else {
            // Like OpenSSH: a wrong password may be tried again.
            Auth::Reject {
                proceed_with_methods: Some(MethodSet::from([MethodKind::Password].as_slice())),
                partial_success: false,
            }
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)
    }

    async fn shell_request(
        &mut self,
        id: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let Some(channel) = self.channels.remove(&id) else {
            return session.channel_failure(id);
        };
        session.channel_success(id)?;
        tokio::spawn(shell(channel, false));
        Ok(())
    }

    async fn exec_request(
        &mut self,
        id: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let Some(channel) = self.channels.remove(&id) else {
            return session.channel_failure(id);
        };
        session.channel_success(id)?;
        let command = String::from_utf8_lossy(data).into_owned();
        if command.contains("BOXFISH_INIT") {
            tokio::spawn(shell(channel, true));
            return Ok(());
        }
        let answer = match command.as_str() {
            // The look at processor, memory and disks for the status bar.
            stats if stats.starts_with("head -n 1 /proc/stat") => {
                static LOOKS: AtomicU64 = AtomicU64::new(0);
                let n = LOOKS.fetch_add(1, Ordering::Relaxed);
                Some(format!(
                    "cpu  {} 0 0 {} 0 0 0 0 0 0\nMemTotal: 16777216 kB\n\
                     MemAvailable: 11324620 kB\nBOXFISH_DF\n\
                     /dev/sda1 41943040 32505856 7444889 82% /\n\
                     /dev/sdb1 209715200 190840832 18874368 91% /srv\n",
                    n * 31,
                    n * 69
                ))
            }
            _ if command.contains("/etc/os-release") => Some(OS_RELEASE.to_string()),
            "uptime" => Some(UPTIME.to_string()),
            "df -h /" => Some(DF.to_string()),
            _ => None,
        };
        tokio::spawn(async move {
            if let Some(answer) = &answer {
                let _ = channel.data_bytes(answer.as_bytes().to_vec()).await;
            }
            let _ = channel
                .exit_status(if answer.is_some() { 0 } else { 127 })
                .await;
            let _ = channel.eof().await;
            let _ = channel.close().await;
        });
        Ok(())
    }
}

async fn say(channel: &Channel<Msg>, text: impl Into<String>) -> bool {
    channel.data_bytes(text.into().into_bytes()).await.is_ok()
}

fn logs() -> String {
    let line = |level: &str, color: u8, text: &str| {
        format!("12:04:{color:02} \x1b[{color}m{level:<5}\x1b[0m {text}\r\n")
    };
    [
        line("INFO", 32, "order 48213 paid"),
        line("INFO", 32, "mail queued for 2 recipients"),
        line("WARN", 33, "slow query 1.8s: select * from orders"),
        line("ERROR", 31, "mail: connection refused"),
        line("INFO", 36, "worker 3 restarted"),
    ]
    .concat()
}

fn colors() -> String {
    let row = |from: u8| {
        (from..from + 8)
            .map(|color| format!("\x1b[{color}m color{color} \x1b[0m"))
            .collect::<String>()
    };
    format!("{}\r\n{}\r\n", row(30), row(90))
}

/// Runs one line. `None` ends the shell with that exit code.
async fn run(channel: &Channel<Msg>, line: &str) -> Result<(), u32> {
    let mut words = line.split_whitespace();
    let answer = match (words.next(), words.next()) {
        (None, _) => String::new(),
        (Some("exit"), code) => return Err(code.and_then(|code| code.parse().ok()).unwrap_or(0)),
        (Some("logs"), _) => logs(),
        (Some("colors"), _) => colors(),
        (Some("flood"), Some(lines)) => {
            for at in 0..lines.parse().unwrap_or(0) {
                if !say(
                    channel,
                    format!("{at:>8} the quick brown fox jumps over the lazy dog\r\n"),
                )
                .await
                {
                    break;
                }
            }
            String::new()
        }
        (Some(command), _) => format!("{command}: command not found\r\n"),
    };
    say(channel, answer).await;
    Ok(())
}

/// The prompt with the marks of a shell that tells its commands apart.
fn marked(code: u32) -> String {
    format!("\x1b]133;D;{code}\x07\x1b]133;A\x07{PROMPT}\x1b]133;B\x07")
}

async fn shell(mut channel: Channel<Msg>, marks: bool) {
    let prompt = |code| match marks {
        true => marked(code),
        false => PROMPT.to_string(),
    };
    say(
        &channel,
        format!("Welcome to demo (Ubuntu 24.04 LTS)\r\n\r\n{}", prompt(0)),
    )
    .await;
    let mut line = Vec::new();
    while let Some(message) = channel.wait().await {
        let ChannelMsg::Data { data } = message else {
            continue;
        };
        for byte in data.iter().copied() {
            match byte {
                b'\r' | b'\n' => {
                    say(&channel, "\r\n").await;
                    let text = String::from_utf8_lossy(&std::mem::take(&mut line)).into_owned();
                    if marks && !text.trim().is_empty() {
                        say(&channel, "\x1b]133;C\x07").await;
                    }
                    let known = ["logs", "colors", "flood"];
                    let first = text.split_whitespace().next().unwrap_or("logs");
                    let code = if known.contains(&first) { 0 } else { 127 };
                    if let Err(code) = run(&channel, &text).await {
                        say(&channel, "logout\r\n").await;
                        let _ = channel.exit_status(code).await;
                        let _ = channel.eof().await;
                        let _ = channel.close().await;
                        return;
                    }
                    say(&channel, prompt(code)).await;
                }
                // Backspace.
                0x7f | 0x08 => {
                    if line.pop().is_some() {
                        say(&channel, "\x08 \x08").await;
                    }
                }
                byte if byte >= 0x20 => {
                    line.push(byte);
                    let _ = channel.data_bytes(vec![byte]).await;
                }
                _ => {}
            }
        }
    }
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let port: u16 = args
        .next()
        .and_then(|port| port.parse().ok())
        .unwrap_or(2222);
    let password: Arc<str> = args.next().unwrap_or_else(|| "demo".into()).into();

    let mut config = russh::server::Config::default();
    config.keys = vec![
        PrivateKey::random(&mut russh::keys::key::safe_rng(), Algorithm::Ed25519)
            .expect("a host key"),
    ];
    config.methods = MethodSet::from([MethodKind::Password].as_slice());
    config.auth_rejection_time = Duration::from_millis(200);
    config.auth_rejection_time_initial = Some(Duration::ZERO);
    config.inactivity_timeout = None;
    let config = Arc::new(config);

    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("the port is free");
    println!("demo sshd on 127.0.0.1:{port}");
    while let Ok((socket, _)) = listener.accept().await {
        let connection = Connection {
            password: password.clone(),
            channels: HashMap::new(),
        };
        let config = config.clone();
        tokio::spawn(async move {
            if let Ok(session) = russh::server::run_stream(config, socket, connection).await {
                let _ = session.await;
            }
        });
    }
}
