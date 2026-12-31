//! Boxfish's screens for AI agents: who is connected, what they ask to do,
//! what is always allowed and what was done.
//!
//! The window creates one [`Agents`] and keeps it fed: [`Agents::set_hosts`]
//! after every change of the hosts and [`Agents::set_screen`] for the text of
//! open terminals. [`AgentsPage`] is the page, [`RequestCard`] floats over
//! any screen: put it last into a `relative` element that fills the window.
//! The window's root must be `gpui_kit::base::Root`, and [`asset`] must be
//! served from the application's `AssetSource`.

#[macro_use]
extern crate boxfish_lang;

extern crate gpui_kit as gpui;

mod card;
mod connect;
mod filter;
mod flash;
mod hub;
mod names;
mod page;
mod passes;
mod telegram;
#[cfg(test)]
mod tests;
mod unasked;

pub use boxfish_telegram as bot;
pub use card::{GUARD, RequestCard};
pub use connect::open_connect;
pub use hub::{Agents, AgentsConfig, AgentsEvent, Allow, Waiting, same_host};
pub use names::{cut_name, name_width, names_tip, one_line};
pub use page::AgentsPage;
pub use passes::PassStrips;
pub use unasked::ActionNotices;

use gpui_kit::{AssetSource, Result, SharedString, assets::icon_assets};
use std::borrow::Cow;

icon_assets!(
    Icons,
    [
        Bot,
        Box,
        Check,
        Copy,
        File,
        Play,
        Plus,
        Server,
        Square,
        Terminal,
        Timer,
        Trash,
        TriangleAlert,
        X
    ]
);

/// Bytes of an icon these screens draw, for the application's `AssetSource`.
/// `None` for paths the crate does not own.
pub fn asset(path: &str) -> Option<Cow<'static, [u8]>> {
    Icons.load(path).ok().flatten()
}

/// The crate's icons plus GPUI Kit's own, for a program that has no other.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match asset(path) {
            Some(bytes) => Ok(Some(bytes)),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}
