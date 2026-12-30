//! Boxfish's snippets and tunnels.
//!
//! The application keeps the [`Store`](boxfish_core::store::Store). The views
//! here take a copy of what they show (`set_data`) and report what the person
//! asked for as events; the application applies a change to the store, saves
//! it and hands the new data back.
//!
//! Call [`init`] once after `gpui_kit::init` and serve [`asset`] from the
//! application's `AssetSource`. Questions are asked in dialogs, so the
//! window's root must be `gpui_kit::base::Root`.

#[macro_use]
extern crate boxfish_lang;

extern crate gpui_kit as gpui;

mod dialogs;
mod icons;
mod snippet_view;
mod snippets;
mod tunnel_view;
mod tunnels;

pub use dialogs::{command_body, confirm, confirm_primary};
pub use icons::{Assets, asset};
pub use snippet_view::{SnippetEvent, SnippetView, Snippets, command_line};
pub use snippets::{Owner, SnippetChange, paste_text, run_bytes, visible};
pub use tunnel_view::{TunnelsEvent, TunnelsPage};
pub use tunnels::{
    Connector, TunnelChange, TunnelDraft, TunnelProblems, TunnelState, Tunnels, browser_url,
    host_removal_note,
};

/// Registers the key bindings of the views.
pub fn init(cx: &mut gpui_kit::App) {
    dialogs::bind_keys(cx);
}

#[cfg(test)]
mod tests;
