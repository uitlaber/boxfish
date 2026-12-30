//! The few calls of the Telegram Bot API that Boxfish makes.
//!
//! The token is part of the address of every call, so nothing here ever puts
//! an address, a request or a server's words into an error: [`ApiError`] has
//! no text of its own.

use http_body_util::{BodyExt as _, Full, Limited};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use rustls_platform_verifier::BuilderVerifierExt as _;
use serde_json::Value;
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::{self, ClientConfig, pki_types::ServerName};

const HOST: &str = "api.telegram.org";
/// The longest answer read: 100 updates fit many times over.
const ANSWER: usize = 4 * 1024 * 1024;

/// A bot token. It shows itself nowhere.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Token(String);

impl Token {
    /// `123456:AA…`, as BotFather gives it. Anything else would change the
    /// address it becomes a part of.
    pub(crate) fn new(text: &str) -> Option<Self> {
        let text = text.trim();
        let (id, secret) = text.split_once(':')?;
        let digits = !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit());
        let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
        let right = digits && (20..=100).contains(&secret.len()) && secret.bytes().all(word);
        right.then(|| Self(text.to_string()))
    }

    /// Only for the protected store of the system.
    pub(crate) fn secret(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(…)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApiError {
    /// No connection, no answer in time, or a certificate that did not check
    /// out.
    Offline,
    /// The token is not one of a bot, or was revoked.
    Unauthorized,
    /// The person blocked the bot.
    Blocked,
    /// Another program reads this bot's updates.
    Conflict,
    /// The bot sends its updates to a web address.
    Webhook,
    /// Too many calls; this many seconds to wait.
    Wait(u64),
    /// Refused for another reason, with the code.
    Refused(u64),
}

/// Where the calls go.
#[derive(Clone)]
pub(crate) struct Server {
    host: String,
    port: u16,
    tls: bool,
}

impl Server {
    pub(crate) fn telegram() -> Self {
        Self {
            host: HOST.into(),
            port: 443,
            tls: true,
        }
    }

    /// A stand-in of a test, only on this computer.
    #[cfg(any(test, feature = "test-api"))]
    pub(crate) fn local(port: u16) -> Self {
        Self {
            host: "127.0.0.1".into(),
            port,
            tls: false,
        }
    }
}

/// The system's own check of certificates, made once.
// `ring` is what the SSH core already brings; the provider rustls prefers now
// would add a second library of cryptography, in C, to the program.
#[allow(deprecated)]
static TLS: LazyLock<Option<Arc<ClientConfig>>> = LazyLock::new(|| {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .ok()?;
    let config = builder.with_platform_verifier().ok()?.with_no_client_auth();
    Some(Arc::new(config))
});

#[derive(Clone)]
pub(crate) struct Api {
    server: Server,
    token: Token,
}

impl Api {
    pub(crate) fn new(server: Server, token: Token) -> Self {
        Self { server, token }
    }

    /// Calls a method and gives its `result`. A redirect is not followed: it
    /// is an ordinary refusal.
    pub(crate) async fn call(
        &self,
        method: &str,
        body: Value,
        patience: Duration,
    ) -> Result<Value, ApiError> {
        let exchange = async {
            let address = (self.server.host.as_str(), self.server.port);
            let stream = TcpStream::connect(address)
                .await
                .map_err(|_| ApiError::Offline)?;
            match self.server.tls {
                false => self.send(stream, method, body).await,
                true => {
                    let config = TLS.clone().ok_or(ApiError::Offline)?;
                    let name = ServerName::try_from(self.server.host.clone())
                        .map_err(|_| ApiError::Offline)?;
                    let stream = TlsConnector::from(config)
                        .connect(name, stream)
                        .await
                        .map_err(|_| ApiError::Offline)?;
                    self.send(stream, method, body).await
                }
            }
        };
        tokio::time::timeout(patience, exchange)
            .await
            .unwrap_or(Err(ApiError::Offline))
    }

    async fn send<S>(&self, stream: S, method: &str, body: Value) -> Result<Value, ApiError>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(|_| ApiError::Offline)?;
        let driver = tokio::spawn(connection);
        let request = hyper::Request::post(format!("/bot{}/{method}", self.token.secret()))
            .header(hyper::header::HOST, self.server.host.as_str())
            .header(hyper::header::CONTENT_TYPE, "application/json")
            .header(hyper::header::CONNECTION, "close")
            .body(Full::new(Bytes::from(body.to_string())))
            .map_err(|_| ApiError::Offline)?;
        let answer = async {
            let response = sender
                .send_request(request)
                .await
                .map_err(|_| ApiError::Offline)?;
            let status = response.status().as_u16();
            let body = Limited::new(response.into_body(), ANSWER)
                .collect()
                .await
                .map_err(|_| ApiError::Offline)?
                .to_bytes();
            read(status, &body)
        }
        .await;
        driver.abort();
        answer
    }
}

fn read(status: u16, body: &[u8]) -> Result<Value, ApiError> {
    let mut answer: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    if answer["ok"] == true {
        return Ok(answer["result"].take());
    }
    let code = answer["error_code"].as_u64().unwrap_or(status.into());
    let about = answer["description"].as_str().unwrap_or_default();
    Err(match code {
        // A token of the right shape that is nobody's gives 404.
        401 | 404 => ApiError::Unauthorized,
        403 => ApiError::Blocked,
        409 if about.contains("webhook") => ApiError::Webhook,
        409 => ApiError::Conflict,
        429 => ApiError::Wait(
            answer["parameters"]["retry_after"]
                .as_u64()
                .unwrap_or(30)
                .clamp(1, 3600),
        ),
        // Saying the same again changes nothing, and is not a failure.
        400 if about.contains("message is not modified") => return Ok(Value::Null),
        // Somebody's proxy or a broken server.
        code if code >= 500 || code < 300 && answer.is_null() => ApiError::Offline,
        code => ApiError::Refused(code),
    })
}
