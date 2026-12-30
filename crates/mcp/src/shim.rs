//! `boxfish mcp`: what an agent actually starts. It keeps the MCP session
//! with the agent and passes every tool call to the window, connecting when
//! a call comes, so the agent may start before the window and outlive it.
//! It holds no keys, opens no SSH connections and decides nothing: every
//! access check happens in the window. It never starts the window.

use crate::pipe::{self, ConnectError, Endpoint};
use crate::server::{INTERRUPTED, PROJECT, server_config, text_result};
use crate::tools;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientCapabilities, ClientConfig, Implementation,
    InitializeRequestParams, InitializeResult, ListToolsResult, PaginatedRequestParams,
    RequestMetaObject, ServerConfig,
};
use rmcp::service::{Peer, RequestContext, RoleClient, RunningService, ServiceError};
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::Duration;

/// Runs until the agent hangs up. Call it from `main` when the first
/// argument is `mcp`, before anything touches stdout.
pub fn run() -> ExitCode {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    let code = match &runtime {
        Ok(runtime) => runtime.block_on(serve()),
        Err(_) => 1,
    };
    // A read of stdin cannot be interrupted: dropping the runtime, or
    // returning from `main`, would wait for it for ever. Exit while it lives.
    // Leaving also closes the channel, and the window withdraws whatever
    // this agent still had waiting.
    std::process::exit(code)
}

async fn serve() -> i32 {
    match Relay::default().serve(rmcp::transport::stdio()).await {
        Ok(running) => {
            let _ = running.waiting().await;
            0
        }
        Err(_) => 1,
    }
}

fn why(error: &ConnectError) -> String {
    match error {
        ConnectError::NotRunning => "Boxfish is not running. Ask the user to start Boxfish, \
            then call the tool again."
            .into(),
        ConnectError::Untrusted => "The Boxfish channel is held by a process of another user, \
            so it was not used. Tell the user."
            .into(),
        ConnectError::Io(error) => format!(
            "Boxfish could not be reached ({}). Ask the user to check that Boxfish is \
             running, then call the tool again.",
            error.kind()
        ),
    }
}

/// The name of the folder the agent was started in: its last component only,
/// never the path. Both Claude Code and Codex start the relay there. The home
/// folder is not a project, and its name is the name of the person.
fn project() -> Option<String> {
    let dir = std::env::var_os("CLAUDE_PROJECT_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())?;
    if std::env::home_dir().is_some_and(|home| home == dir) {
        return None;
    }
    Some(dir.file_name()?.to_string_lossy().into_owned())
}

type Link = RunningService<RoleClient, ClientConfig>;

#[derive(Default)]
struct Relay {
    /// The connection to the window, made at the first call and again after
    /// the window was restarted.
    link: tokio::sync::Mutex<Option<Link>>,
    /// What the agent calls itself; passed on to the window as it is.
    agent: Mutex<Option<Implementation>>,
}

impl Relay {
    fn hear(&self, client: Option<Implementation>) {
        if let Some(client) = client {
            *self.agent.lock().unwrap() = Some(client);
        }
    }

    /// A live connection to the window. Nothing has been sent when this fails.
    async fn window(&self) -> Result<Peer<RoleClient>, ConnectError> {
        let mut link = self.link.lock().await;
        if let Some(open) = link.as_ref().filter(|open| !open.is_transport_closed()) {
            return Ok(open.peer().clone());
        }
        *link = None;
        let stream = pipe::connect(&Endpoint::for_current_user()?).await?;
        let agent = self.agent.lock().unwrap().clone();
        let agent = agent.unwrap_or_else(|| Implementation::new("", ""));
        let config = ClientConfig::new(ClientCapabilities::default(), agent);
        let greeting = tokio::time::timeout(Duration::from_secs(10), config.serve(stream));
        let open = match greeting.await {
            Ok(Ok(open)) => open,
            _ => {
                let error = std::io::Error::other("no MCP greeting from Boxfish");
                return Err(ConnectError::Io(error));
            }
        };
        let peer = open.peer().clone();
        *link = Some(open);
        Ok(peer)
    }
}

impl ServerHandler for Relay {
    fn get_info(&self) -> ServerConfig {
        server_config()
    }

    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        self.hear(Some(request.client_info.clone()));
        context.peer.set_peer_info(request.clone());
        self.negotiate_initialize(&request)
    }

    /// Answered without the window, so the agent sees the tools at once.
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.hear(context.client_info());
        Ok(ListToolsResult::with_all_items(tools::all()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.hear(context.client_info());
        let window = match self.window().await {
            Ok(window) => window,
            Err(error) => return Ok(text_result(why(&error), true)),
        };
        let mut call = CallToolRequestParams::new(request.name);
        call.arguments = request.arguments;
        if let Some(name) = project() {
            let mut meta = serde_json::Map::new();
            meta.insert(PROJECT.into(), name.into());
            call.meta = Some(RequestMetaObject::from(meta));
        }
        let answer = tokio::select! {
            answer = window.call_tool(call) => answer,
            // Dropping the call tells the window to withdraw it.
            _ = context.ct.cancelled() => {
                return Err(ErrorData::internal_error("cancelled", None));
            }
        };
        match answer {
            Ok(result) => Ok(result.into()),
            Err(ServiceError::McpError(error)) => Err(error),
            // Sent, but no answer came back. It is never sent a second time:
            // a command may already have run.
            Err(_) => Ok(text_result(INTERRUPTED.into(), true)),
        }
    }
}
