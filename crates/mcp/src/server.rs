//! The MCP server inside the window: one connection per agent.

use crate::broker::{Broker, Call};
use crate::pipe::{Endpoint, Listener};
use crate::types::AgentId;
use crate::{runtime, tools};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    InitializeRequestParams, InitializeResult, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use std::io;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

/// Where in `_meta` the relay puts the folder the agent was started in.
pub(crate) const PROJECT: &str = "boxfish/project";

pub(crate) fn server_config() -> ServerConfig {
    ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
        .with_server_info(Implementation::new("boxfish", env!("CARGO_PKG_VERSION")))
        .with_instructions(tools::INSTRUCTIONS)
}

pub(crate) fn text_result(text: String, failed: bool) -> CallToolResponse {
    let content = vec![ContentBlock::text(text)];
    match failed {
        true => CallToolResult::error(content).into(),
        false => CallToolResult::success(content).into(),
    }
}

/// For a call the closing window cut short, whichever side notices first.
pub(crate) const INTERRUPTED: &str = "The connection to Boxfish was lost during this call: the \
    Boxfish window was probably closed. The action may or may not have been carried out. Do not \
    simply repeat it: first check what happened on the server, or ask the user.";

struct Handler {
    broker: Broker,
    agent: AgentId,
    /// Fires when the window stops serving agents.
    closing: CancellationToken,
}

impl Handler {
    /// Without the old handshake the name comes with every request.
    fn hear(&self, context: &RequestContext<RoleServer>) {
        if let Some(client) = context.client_info() {
            self.broker
                .agent_says(self.agent, &client.name, &client.version);
        }
    }
}

impl ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        server_config()
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        let client = &request.client_info;
        self.broker
            .agent_says(self.agent, &client.name, &client.version);
        context.peer.set_peer_info(request.clone());
        self.negotiate_initialize(&request)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.hear(&context);
        Ok(ListToolsResult::with_all_items(tools::all()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.hear(&context);
        let arguments = request.arguments.unwrap_or_default();
        let mut call = match tools::parse(&request.name, &arguments) {
            Ok(call) => call,
            Err(message) => return Ok(text_result(message, true)),
        };
        // The relay says which folder the agent works in; an older one does
        // not.
        if let Call::Act(act) = &mut call {
            let project = context.meta.0.get(PROJECT).and_then(|name| name.as_str());
            act.project = project.unwrap_or_default().to_string();
        }
        let done = self
            .broker
            .handle(self.agent, call, context.ct.clone())
            .await;
        Ok(match done {
            Ok(value) => {
                let text = serde_json::to_string_pretty(&value).unwrap_or_default();
                text_result(text, false)
            }
            // Cut by the window closing, not by the agent or a rule.
            Err(_) if self.closing.is_cancelled() => text_result(INTERRUPTED.into(), true),
            Err(refusal) => text_result(refusal.message, true),
        })
    }
}

async fn connection<S>(broker: Broker, stream: S, stop: CancellationToken)
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let Some((agent, _gone)) = broker.agent_open() else {
        return;
    };
    let handler = Handler {
        broker: broker.clone(),
        agent,
        closing: stop.clone(),
    };
    let served = tokio::select! {
        served = handler.serve(stream) => served.ok(),
        _ = stop.cancelled() => None,
    };
    if let Some(running) = served {
        let hang_up = running.cancellation_token();
        let mut ended = std::pin::pin!(running.waiting());
        tokio::select! {
            // The agent hung up.
            _ = &mut ended => {}
            // The window stops listening: hang up on the agent.
            _ = stop.cancelled() => {
                hang_up.cancel();
                let _ = tokio::time::timeout(Duration::from_secs(2), ended).await;
            }
        }
    }
    broker.agent_close(agent);
}

/// The listening side. Dropping it stops listening and disconnects every
/// agent that came through it.
pub struct Server {
    stop: CancellationToken,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Broker {
    /// Starts listening for agents. Fails when the channel name is taken:
    /// another Boxfish window with the same data folder is running, or some
    /// other process occupies the name.
    pub fn serve(&self, endpoint: &Endpoint) -> io::Result<Server> {
        let _runtime = runtime().enter();
        let mut listener = Listener::bind(endpoint)?;
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        let broker = self.clone();
        runtime().spawn(async move {
            loop {
                let accepted = tokio::select! {
                    accepted = listener.accept() => accepted,
                    _ = stopped.cancelled() => return,
                };
                match accepted {
                    Ok(stream) => {
                        tokio::spawn(connection(broker.clone(), stream, stopped.child_token()));
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
                }
            }
        });
        Ok(Server { stop })
    }

    /// Serves one agent over any byte stream, until the stream closes.
    pub fn serve_stream<S>(&self, stream: S)
    where
        S: AsyncRead + AsyncWrite + Send + 'static,
    {
        runtime().spawn(connection(self.clone(), stream, CancellationToken::new()));
    }
}
