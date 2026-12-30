//! The hosts a person was on lately, and the way to open one from outside the
//! window: the menu of the Dock icon, and whatever else stands in the system.

use crate::app::Boxfish;
use boxfish_core::model::{Environment, Host, HostId};
use gpui_kit::*;

/// A host picked in a menu of the system.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = boxfish, no_json)]
pub struct OpenRecent(pub HostId);

actions!(boxfish, [NewConnection]);

/// Answers [`OpenRecent`] and [`NewConnection`], bringing the window forward
/// first.
pub fn answer(window: &Window, cx: &mut Context<Boxfish>, forward: fn(&Window, &mut App)) {
    let (handle, weak) = (window.window_handle(), cx.weak_entity());
    App::on_action(cx, move |picked: &OpenRecent, cx: &mut App| {
        let (id, weak) = (picked.0.clone(), weak.clone());
        // The window may be busy with the action.
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                forward(window, cx);
                let _ = weak.update(cx, |app, cx| app.open_recent(&id, window, cx));
            });
        });
    });
    let weak = cx.weak_entity();
    App::on_action(cx, move |_: &NewConnection, cx: &mut App| {
        let weak = weak.clone();
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                forward(window, cx);
                let _ = weak.update(cx, |app, cx| {
                    // A picker that waits for a pane beside is another question.
                    app.close_switcher(window, cx);
                    app.open_switcher(window, cx);
                });
            });
        });
    });
}

/// How many hosts a menu of the system offers.
const RECENT: usize = 5;

/// The longest name in a menu of the system, in characters.
const LONGEST: usize = 40;

/// A name short enough for a menu of the system.
pub fn cut(name: &str) -> String {
    match name.char_indices().nth(LONGEST) {
        Some(_) => {
            let kept: String = name.chars().take(LONGEST - 1).collect();
            format!("{}…", kept.trim_end())
        }
        None => name.to_string(),
    }
}

/// The hosts connected to lately, the latest first. One that lost its address
/// has nowhere to go and is left out.
pub fn recent_hosts(hosts: &[Host]) -> Vec<&Host> {
    let mut recent: Vec<&Host> = hosts
        .iter()
        .filter(|host| host.last_used.is_some() && !host.address.trim().is_empty())
        .collect();
    recent.sort_by_key(|host| std::cmp::Reverse(host.last_used));
    recent.truncate(RECENT);
    recent
}

/// The name of a host in a menu of the system, where no colour can mark a
/// production one.
pub fn menu_title(host: &Host) -> String {
    let name = match host.name.trim() {
        "" => host.target(),
        name => name.to_string(),
    };
    let name = cut(&name);
    match host.environment {
        Environment::Production => t!("{name} — боевой", name = name),
        _ => name,
    }
}

impl Boxfish {
    /// Opens a tab to the host, as a click in the host list does. A host that
    /// is no longer in the list is not opened.
    pub fn open_recent(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .store
            .as_ref()
            .and_then(|store| store.host(id))
            .is_none()
        {
            return;
        }
        self.close_switcher(window, cx);
        self.connect_to(id, window, cx);
    }
}
