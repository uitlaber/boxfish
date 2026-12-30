//! Boxfish core: data, storage and SSH. Knows nothing about the UI,
//! so the window and the MCP server share the same functions.

#[macro_use]
extern crate boxfish_lang;

#[cfg(target_os = "macos")]
pub mod exclusive;
pub mod kept;
pub mod model;
pub mod seal;
pub mod secrets;
pub mod ssh;
pub mod ssh_config;
pub mod store;
pub mod text;
pub mod theme;
pub mod variables;
pub mod versions;
