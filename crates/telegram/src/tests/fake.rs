//! Enough of the Bot API to test against, on 127.0.0.1 and nowhere else.

use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;

/// A message of the bot as the person sees it now.
#[derive(Debug, Clone)]
pub struct Message {
    pub id: i64,
    pub text: String,
    /// Label and the value a press sends.
    pub buttons: Vec<(String, String)>,
    entities: Vec<(String, usize, usize)>,
}

impl Message {
    pub fn labels(&self) -> Vec<String> {
        self.buttons
            .iter()
            .map(|(label, _)| label.clone())
            .collect()
    }

    pub fn button(&self, label: &str) -> String {
        let found = self.buttons.iter().find(|(text, _)| text.contains(label));
        found
            .unwrap_or_else(|| panic!("no button {label}: {self:?}"))
            .1
            .clone()
    }

    /// Every place where `part` stands lies inside one `code` or `pre`.
    pub fn is_code(&self, part: &str) -> bool {
        let text: Vec<u16> = self.text.encode_utf16().collect();
        let part: Vec<u16> = part.encode_utf16().collect();
        let places: Vec<usize> = (0..text.len())
            .filter(|at| text[*at..].starts_with(&part))
            .collect();
        !places.is_empty()
            && places.iter().all(|at| {
                self.entities.iter().any(|(kind, offset, length)| {
                    matches!(kind.as_str(), "code" | "pre")
                        && *offset <= *at
                        && at + part.len() <= offset + length
                })
            })
    }
}

#[derive(Default)]
struct State {
    calls: Vec<(String, Value)>,
    updates: Vec<Value>,
    next_update: i64,
    messages: Vec<Message>,
    once: HashMap<String, VecDeque<(u16, Value)>>,
    always: HashMap<String, (u16, Value)>,
    redirect: Option<u16>,
}

struct Shared {
    token: String,
    state: Mutex<State>,
    down: AtomicBool,
    revoked: AtomicBool,
    connections: AtomicUsize,
}

pub struct Fake {
    pub port: u16,
    shared: Arc<Shared>,
    runtime: Option<Runtime>,
}

impl Drop for Fake {
    /// A test may let go of it on the runtime of the agents.
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

fn message(body: &Value, id: i64) -> Message {
    let buttons = body["reply_markup"]["inline_keyboard"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|row| row.as_array().into_iter().flatten())
        .map(|button| {
            let text = |name: &str| button[name].as_str().unwrap().to_string();
            (text("text"), text("callback_data"))
        })
        .collect();
    let entities = body["entities"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|entity| {
            (
                entity["type"].as_str().unwrap().to_string(),
                entity["offset"].as_u64().unwrap() as usize,
                entity["length"].as_u64().unwrap() as usize,
            )
        })
        .collect();
    Message {
        id,
        text: body["text"].as_str().unwrap_or_default().to_string(),
        buttons,
        entities,
    }
}

impl Fake {
    pub fn start(token: &str) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(Shared {
            token: token.into(),
            state: Mutex::default(),
            down: AtomicBool::new(false),
            revoked: AtomicBool::new(false),
            connections: AtomicUsize::new(0),
        });
        let serving = shared.clone();
        runtime.spawn(async move {
            let listener = TcpListener::from_std(listener).unwrap();
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                serving.connections.fetch_add(1, SeqCst);
                if !serving.down.load(SeqCst) {
                    tokio::spawn(serve(serving.clone(), stream));
                }
            }
        });
        Self {
            port,
            shared,
            runtime: Some(runtime),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared.state.lock().unwrap()
    }

    fn update(&self, mut update: Value) {
        let mut state = self.state();
        state.next_update += 1;
        update["update_id"] = state.next_update.into();
        state.updates.push(update);
    }

    /// Somebody writes to the bot.
    pub fn say(&self, from: i64, chat: i64, kind: &str, text: &str) {
        self.update(json!({"message": {
            "message_id": 9000, "text": text,
            "from": {"id": from, "is_bot": false},
            "chat": {"id": chat, "type": kind},
        }}));
    }

    /// Somebody presses a button.
    pub fn press(&self, from: i64, chat: i64, kind: &str, message: i64, data: &str) {
        self.update(json!({"callback_query": {
            "id": "q", "data": data,
            "from": {"id": from},
            "message": {"message_id": message, "chat": {"id": chat, "type": kind}},
        }}));
    }

    pub fn messages(&self) -> Vec<Message> {
        self.state().messages.clone()
    }

    pub fn bodies(&self, method: &str) -> Vec<Value> {
        let state = self.state();
        state
            .calls
            .iter()
            .filter(|(name, _)| method.is_empty() || name == method)
            .map(|(_, body)| body.clone())
            .collect()
    }

    pub fn count(&self, method: &str) -> usize {
        self.bodies(method).len()
    }

    /// Every text that ever went to the person.
    pub fn sent_texts(&self) -> Vec<String> {
        self.bodies("")
            .iter()
            .filter_map(|body| body["text"].as_str().map(String::from))
            .collect()
    }

    pub fn connections(&self) -> usize {
        self.shared.connections.load(SeqCst)
    }

    pub fn down(&self, down: bool) {
        self.shared.down.store(down, SeqCst);
    }

    pub fn revoke(&self) {
        self.shared.revoked.store(true, SeqCst);
    }

    pub fn fail(&self, method: &str, status: u16, answer: Value) {
        let mut state = self.state();
        state
            .once
            .entry(method.into())
            .or_default()
            .push_back((status, answer));
    }

    pub fn fail_always(&self, method: &str, status: u16, answer: Value) {
        self.state().always.insert(method.into(), (status, answer));
    }

    pub fn heal(&self) {
        self.state().always.clear();
    }

    pub fn redirect(&self, port: u16) {
        self.state().redirect = Some(port);
    }
}

async fn serve(shared: Arc<Shared>, mut stream: TcpStream) {
    let Some((path, body)) = read(&mut stream).await else {
        return;
    };
    let (status, answer, location) = handle(&shared, &path, body).await;
    let answer = answer.to_string();
    let location = location.map_or(String::new(), |port| {
        format!("Location: http://127.0.0.1:{port}{path}\r\n")
    });
    let response = format!(
        "HTTP/1.1 {status} X\r\n{location}Content-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

async fn read(stream: &mut TcpStream) -> Option<(String, Value)> {
    let mut data = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let count = stream.read(&mut chunk).await.ok()?;
        if count == 0 {
            return None;
        }
        data.extend_from_slice(&chunk[..count]);
        let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&data[..end]).into_owned();
        let length: usize = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().ok())?
            })
            .unwrap_or(0);
        if data.len() >= end + 4 + length {
            let path = head.split_whitespace().nth(1)?.to_string();
            let body = serde_json::from_slice(&data[end + 4..]).unwrap_or(Value::Null);
            return Some((path, body));
        }
    }
}

async fn handle(shared: &Shared, path: &str, body: Value) -> (u16, Value, Option<u16>) {
    let right = format!("/bot{}/", shared.token);
    let method = path.rsplit('/').next().unwrap_or_default().to_string();
    let refused = (401, json!({"ok": false, "error_code": 401}), None);
    {
        let mut state = shared.state.lock().unwrap();
        state.calls.push((method.clone(), body.clone()));
        if let Some(port) = state.redirect {
            return (307, Value::Null, Some(port));
        }
        if !path.starts_with(&right) || shared.revoked.load(SeqCst) {
            return refused;
        }
        if let Some((status, answer)) = state.once.get_mut(&method).and_then(VecDeque::pop_front) {
            return (status, answer, None);
        }
        if let Some((status, answer)) = state.always.get(&method) {
            return (*status, answer.clone(), None);
        }
    }
    let result = match method.as_str() {
        "getMe" => json!({"id": 1, "is_bot": true, "username": "test_boxfish_bot"}),
        "getUpdates" => {
            let offset = body["offset"].as_i64().unwrap_or(0);
            if offset < 0 {
                let mut state = shared.state.lock().unwrap();
                let last = state.updates.pop();
                state.updates.clear();
                last.into_iter().collect()
            } else {
                // A short long poll.
                let mut found = Vec::new();
                for _ in 0..10 {
                    if shared.down.load(SeqCst) || shared.revoked.load(SeqCst) {
                        break;
                    }
                    {
                        let mut state = shared.state.lock().unwrap();
                        state
                            .updates
                            .retain(|u| u["update_id"].as_i64() >= Some(offset));
                        found = state.updates.clone();
                    }
                    if !found.is_empty() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Value::Array(found)
            }
        }
        "sendMessage" => {
            let mut state = shared.state.lock().unwrap();
            let id = state.messages.len() as i64 + 1;
            state.messages.push(message(&body, id));
            json!({"message_id": id})
        }
        "editMessageText" | "editMessageReplyMarkup" => {
            let mut state = shared.state.lock().unwrap();
            let id = body["message_id"].as_i64().unwrap_or(0);
            if let Some(old) = state.messages.iter_mut().find(|m| m.id == id) {
                match method == "editMessageText" {
                    true => *old = message(&body, id),
                    false => old.buttons.clear(),
                }
            }
            json!({"message_id": id})
        }
        _ => json!(true),
    };
    (200, json!({"ok": true, "result": result}), None)
}
