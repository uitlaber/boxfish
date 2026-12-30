//! Terminal widget for GPUI.
//!
//! The widget knows nothing about SSH: it takes bytes from the server with
//! [`TerminalView::write`] (or a [`TerminalWriter`] on any thread) and hands the user's
//! input back as [`TerminalEvent::Input`].
//!
//! ```no_run
//! use boxfish_terminal::{TerminalConfig, TerminalEvent, TerminalView};
//! use gpui_kit::*;
//!
//! fn open(window: &mut Window, cx: &mut App) -> Entity<TerminalView> {
//!     let terminal = cx.new(|cx| TerminalView::new(TerminalConfig::default(), window, cx));
//!     cx.subscribe(&terminal, |terminal, event: &TerminalEvent, cx| match event {
//!         // Send to the SSH channel; here the bytes are echoed back.
//!         TerminalEvent::Input(bytes) => terminal.read(cx).write(bytes),
//!         TerminalEvent::Resized { cols, rows, .. } => println!("{cols}x{rows}"),
//!         _ => {}
//!     })
//!     .detach();
//!     terminal
//! }
//! ```

#[macro_use]
extern crate boxfish_lang;

mod blocks;
mod boxdraw;
mod core;
mod element;
mod inbox;
mod keys;
mod mouse;
mod theme;
mod view;

pub use crate::blocks::{Block, BlockState};
pub use crate::core::{Link, SCROLLBACK_LINES, SearchStatus, SelectionKind, TermEvent, Terminal};
pub use crate::inbox::TerminalWriter;
pub use crate::keys::{encode_key, latin_key};
pub use crate::mouse::{
    MouseAction, Paste, alt_scroll_bytes, mouse_report, paste_bytes, prepare_paste,
};
pub use crate::theme::TerminalTheme;
pub use crate::view::{
    BlockPlace, CopySelection, KEY_CONTEXT, MAX_FONT_SIZE, MIN_FONT_SIZE, PasteClipboard,
    SelectAll, TerminalConfig, TerminalEvent, TerminalOptions, TerminalStats, TerminalView, init,
};
pub use alacritty_terminal::term::TermMode;
pub use alacritty_terminal::vte::ansi::{CursorShape, NamedColor};
