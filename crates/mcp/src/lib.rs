//! Boxfish for AI agents: an MCP server without any UI.
//!
//! An agent starts `boxfish.exe mcp` ([`shim::run`]), a thin relay from
//! stdio to a local channel only the current user can open. The running
//! window owns the other end ([`Broker::serve`]): it keeps the keys and the
//! SSH connections, and its [`Broker`] decides what an agent may do.

#[macro_use]
extern crate boxfish_lang;

mod broker;
mod docker;
mod journal;
mod ops;
mod pipe;
mod replies;
mod reveal;
mod server;
mod setup;
pub mod shim;
mod tools;
mod types;

pub use broker::{Broker, PhoneDesk};
pub use pipe::Endpoint;
pub use reveal::{Revealed, reveal, reveal_content, without_marks};
pub use server::Server;
pub use setup::{SetupLines, setup_lines};
pub use types::*;

use std::sync::OnceLock;
use tokio::runtime::Runtime;

/// The broker's own threads: the window needs no tokio runtime.
pub(crate) fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("boxfish-mcp")
            .enable_all()
            .build()
            .expect("tokio runtime for MCP")
    })
}
