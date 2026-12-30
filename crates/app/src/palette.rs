//! What the quick picker finds besides hosts: snippets for the terminal on the
//! screen, tunnels, pages, settings and commands.

use crate::{
    app::{Boxfish, View},
    hotkeys,
    settings::Section,
    side::Pane,
};
use boxfish_core::{model::HostId, ssh::ContainerId, variables::variables};
use boxfish_tools::{TunnelState, paste_text};
use gpui_kit::*;

/// Rows of one kind besides hosts.
const EACH: usize = 8;

const PAGES: [(View, &str); 6] = [
    (View::Hosts, mark!("Хосты")),
    (View::Keys, mark!("Ключи")),
    (View::Snippets, mark!("Сниппеты")),
    (View::Tunnels, mark!("Туннели")),
    (View::Agents, mark!("Агенты")),
    (View::Settings, mark!("Настройки")),
];

#[derive(Clone)]
pub enum Goal {
    Host(HostId),
    /// By id. The quick picker never presses Enter in the terminal.
    Snippet(String),
    Tunnel(String),
    Page(View),
    Settings(Section),
    Command(&'static str),
    /// A running container, to open beside a terminal: its id and name.
    Container(ContainerId, String),
}

#[derive(Clone)]
pub struct Found {
    pub group: &'static str,
    /// For the element and the tests.
    pub id: SharedString,
    pub name: SharedString,
    /// On the right: the command of a snippet, the keys, the state.
    pub about: SharedString,
    pub goal: Goal,
}

/// Every word of the query is somewhere in the text.
fn matches(query: &str, text: &str) -> bool {
    let text = text.to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| text.contains(word))
}

impl Boxfish {
    /// Everything but hosts. Nothing for an empty query: the hosts come first.
    pub fn palette_found(&self, query: &str, cx: &App) -> Vec<Found> {
        if query.trim().is_empty() {
            return Vec::new();
        }
        let mut found = self.snippets_found(query, cx);
        found.extend(self.tunnels_found(query, cx));
        found.extend(self.actions_found(query, cx));
        found
    }

    /// The running containers of the server on the screen, to open beside it.
    pub fn containers_found(&self, query: &str, cx: &App) -> Vec<Found> {
        let Some((_, containers)) = self.known_containers(cx) else {
            return Vec::new();
        };
        containers
            .into_iter()
            .filter(|c| matches(query, &format!("{} {}", c.name, c.image)))
            .map(|c| Found {
                group: t!("Контейнеры"),
                id: format!("pick-container-{}", c.name).into(),
                name: c.name.clone().into(),
                about: c.image.clone().into(),
                goal: Goal::Container(c.id, c.name),
            })
            .collect()
    }

    fn snippets_found(&self, query: &str, cx: &App) -> Vec<Found> {
        let Some(store) = &self.store else {
            return Vec::new();
        };
        // Without a shell on the screen there is nowhere to put them.
        let Some(tab) = self.current_tab().filter(|tab| tab.read(cx).is_live()) else {
            return Vec::new();
        };
        let own = store.host(&tab.read(cx).host.id);
        own.into_iter()
            .flat_map(|host| &host.snippets)
            .chain(&store.shared_snippets)
            .filter(|snippet| matches(query, &format!("{} {}", snippet.name, snippet.command)))
            .take(EACH)
            .map(|snippet| Found {
                group: t!("Сниппеты"),
                id: format!("pick-snippet-{}", snippet.id).into(),
                name: snippet.name.clone().into(),
                // The whole command: the row shows its first line.
                about: snippet.command.clone().into(),
                goal: Goal::Snippet(snippet.id.clone()),
            })
            .collect()
    }

    fn tunnels_found(&self, query: &str, cx: &App) -> Vec<Found> {
        let Some(tunnels) = &self.tunnels else {
            return Vec::new();
        };
        let tunnels = tunnels.read(cx);
        tunnels
            .list()
            .iter()
            .filter(|tunnel| {
                let host = tunnels.host(&tunnel.host_id).map_or("", |host| &host.name);
                matches(query, &t!("{} {} туннель", tunnel.name, host))
            })
            .take(EACH)
            .map(|tunnel| Found {
                group: t!("Туннели"),
                id: format!("pick-tunnel-{}", tunnel.id).into(),
                name: tunnel.name.clone().into(),
                about: match tunnels.state(&tunnel.id) {
                    TunnelState::Off => t!("включить"),
                    TunnelState::Connecting => t!("подключается, отменить"),
                    TunnelState::Working { .. } => t!("работает, выключить"),
                    TunnelState::Failed(_) => t!("ошибка, включить снова"),
                }
                .into(),
                goal: Goal::Tunnel(tunnel.id.clone()),
            })
            .collect()
    }

    fn actions_found(&self, query: &str, cx: &App) -> Vec<Found> {
        let on_tab = self.current.is_some();
        let commands = hotkeys::for_palette(on_tab).map(|(id, name)| Found {
            group: t!("Действия"),
            id: format!("pick-command-{id}").into(),
            name: name.into(),
            about: hotkeys::hint(id, on_tab, cx).unwrap_or_default().into(),
            goal: Goal::Command(id),
        });
        let pages = PAGES.into_iter().map(|(view, name)| Found {
            group: t!("Действия"),
            id: format!("pick-page-{name}").into(),
            name: boxfish_lang::get(name).into(),
            about: t!("страница").into(),
            goal: Goal::Page(view),
        });
        let settings = Section::ALL.into_iter().map(|(section, id, name)| Found {
            group: t!("Действия"),
            id: format!("pick-{id}").into(),
            name: t!("Настройки: {name}", name = boxfish_lang::get(name)).into(),
            about: SharedString::default(),
            goal: Goal::Settings(section),
        });
        let mut found: Vec<Found> = commands
            .chain(pages)
            .chain(settings)
            .filter(|found| matches(query, &found.name))
            .collect();
        // Closing is never what a hasty Enter gets first.
        found.sort_by_key(|found| matches!(found.goal, Goal::Command("close")));
        found.truncate(EACH);
        found
    }

    /// Puts a snippet on the prompt of the terminal on the screen; one with
    /// variables opens its fields in the panel first.
    fn pick_snippet(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.current_tab().filter(|tab| tab.read(cx).is_live()) else {
            return;
        };
        let tab = tab.clone();
        let Some(store) = &self.store else {
            return;
        };
        let own = store.host(&tab.read(cx).host.id);
        let Some(command) = own
            .into_iter()
            .flat_map(|host| &host.snippets)
            .chain(&store.shared_snippets)
            .find(|snippet| snippet.id == id)
            .map(|snippet| paste_text(&snippet.command))
        else {
            return;
        };
        let asks = !variables(&command).is_empty();
        tab.update(cx, |tab, cx| {
            tab.show_file(false, window, cx);
            if !asks {
                tab.terminal
                    .update(cx, |terminal, cx| terminal.paste_text(&command, cx));
                return;
            }
            if tab.side.pane != Some(Pane::Snippets) {
                tab.toggle_pane(Pane::Snippets, window, cx);
            }
            if let Some(snippets) = tab.side.snippets.clone() {
                snippets.update(cx, |snippets, cx| {
                    snippets.open_fill(id, false, window, cx);
                });
            }
        });
    }

    /// Does what the row is for; the picker is closed already.
    pub fn palette_go(&mut self, goal: Goal, window: &mut Window, cx: &mut Context<Self>) {
        match goal {
            // The picker opens hosts itself: they may go beside a terminal.
            Goal::Host(_) | Goal::Container(..) => {}
            Goal::Snippet(id) => self.pick_snippet(&id, window, cx),
            Goal::Tunnel(id) => {
                if let Some(tunnels) = self.tunnels.clone() {
                    tunnels.update(cx, |tunnels, cx| tunnels.toggle(&id, window, cx));
                }
            }
            Goal::Page(view) => {
                self.show_tab(None, window, cx);
                self.show_view(view, window, cx);
            }
            Goal::Settings(section) => {
                self.show_tab(None, window, cx);
                self.show_view(View::Settings, window, cx);
                self.show_section(section, window, cx);
            }
            Goal::Command(id) => {
                if let Some(action) = hotkeys::action(id) {
                    window.dispatch_action(action, cx);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn words_match_in_any_order_and_case() {
        assert!(matches("СПРАВА терм", "Ещё терминал справа"));
        assert!(!matches("терминал слева", "Ещё терминал справа"));
    }
}
