//! The icon of Boxfish in the Dock: how many requests of agents wait, a jump
//! for a new one, and a menu with the recent hosts. Neither says what an
//! agent asks to do.

pub use crate::recent::{NewConnection, OpenRecent};
use crate::{
    app::Boxfish,
    recent::{menu_title, recent_hosts},
};
use boxfish_agents::RequestCard;
use boxfish_core::model::HostId;
use gpui_kit::*;
use objc2::MainThreadMarker;
use objc2_app_kit::NSApplication;
use objc2_foundation::NSString;

/// What the Dock shows now.
#[derive(Default)]
pub struct Dock {
    /// The hosts of the menu with their titles; `None` before the first one.
    pub hosts: Option<Vec<(HostId, String)>>,
    pub badge: Option<String>,
}

impl Dock {
    /// Puts the number of waiting requests on the icon; zero takes it away.
    pub fn show_waiting(&mut self, waiting: usize) {
        let badge = (waiting > 0).then(|| waiting.to_string());
        if badge != self.badge {
            set_badge(badge.as_deref());
            self.badge = badge;
        }
    }

    /// Rebuilds the menu when the recent hosts are no longer the same.
    fn show_hosts(&mut self, hosts: Vec<(HostId, String)>, cx: &mut App) {
        if self.hosts.as_ref() == Some(&hosts) {
            return;
        }
        let mut items: Vec<MenuItem> = hosts
            .iter()
            .map(|(id, title)| MenuItem::action(title.clone(), OpenRecent(id.clone())))
            .collect();
        if !items.is_empty() {
            items.push(MenuItem::separator());
        }
        items.push(MenuItem::action(t!("Новое подключение…"), NewConnection));
        cx.set_dock_menu(items);
        self.hosts = Some(hosts);
    }
}

/// AppKit is for the main thread alone; anywhere else, as in tests, there is
/// no icon to put a number on.
fn set_badge(text: Option<&str>) {
    if let Some(main) = MainThreadMarker::new() {
        let text = text.map(NSString::from_str);
        let tile = NSApplication::sharedApplication(main).dockTile();
        tile.setBadgeLabel(text.as_deref());
    }
}

/// Keeps the menu in step with the hosts, answers its items and makes the
/// icon jump for a new request.
pub fn watch(
    app: &mut Boxfish,
    card: &Entity<RequestCard>,
    window: &Window,
    cx: &mut Context<Boxfish>,
) -> Subscription {
    let weak = cx.weak_entity();
    card.update(cx, |card, _| {
        // Called only while the window is not the active one.
        card.on_attention(move |window, cx| {
            let wanted = weak.upgrade().is_some_and(|app| app.read(cx).wants_jump());
            if wanted {
                // One jump; macOS makes none for the active application.
                window.request_attention();
            }
        });
    });

    crate::recent::answer(window, cx, crate::mac::bring_forward);

    app.sync_dock_menu(cx);
    cx.observe_self(|app, cx| app.sync_dock_menu(cx))
}

impl Boxfish {
    /// Whether a new request may make the icon jump: the same setting as for
    /// the notifications.
    pub fn wants_jump(&self) -> bool {
        self.store
            .as_ref()
            .is_none_or(|store| store.settings.agent_notifications)
    }

    fn sync_dock_menu(&mut self, cx: &mut Context<Self>) {
        let hosts = self.store.as_ref().map_or_else(Vec::new, |store| {
            recent_hosts(&store.hosts)
                .into_iter()
                .map(|host| (host.id.clone(), menu_title(host)))
                .collect()
        });
        self.dock.show_hosts(hosts, cx);
    }
}
