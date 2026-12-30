//! Snippets and tunnels inside the window: where their events go and how a
//! tunnel gets its connection.

use crate::{
    app::{Boxfish, View},
    session::{Phase, SessionTab},
};
use boxfish_core::{
    model::{Host, HostId},
    ssh::{self, Session},
};
use boxfish_tools::{
    Connector, SnippetEvent, SnippetView, Snippets, TunnelState, TunnelsEvent, run_bytes,
};
use futures::channel::oneshot;
use gpui_kit::*;

const CANCELLED: &str = mark!("Подключение отменено");

/// What a tunnel gets when it asks for a connection.
pub(crate) enum Lookup {
    Live(Session),
    Wait {
        answer: oneshot::Receiver<Result<Session, String>>,
        /// The tab opened for this tunnel, to leave once it is in.
        opened: Option<WeakEntity<SessionTab>>,
    },
}

pub struct AppConnector(pub WeakEntity<Boxfish>);

impl Connector for AppConnector {
    fn connect(
        &self,
        host: &Host,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Session, String>> {
        let app = self.0.clone();
        let id = host.id.clone();
        // Spawned: nothing here may call back into the tunnels before returning.
        window.spawn(cx, async move |cx| {
            let lookup =
                cx.update(|window, cx| app.update(cx, |app, cx| app.session_for(&id, window, cx)));
            let Ok(Ok(Some(lookup))) = lookup else {
                return Err(boxfish_lang::get(CANCELLED).to_string());
            };
            match lookup {
                Lookup::Live(session) => Ok(session),
                Lookup::Wait { answer, opened } => {
                    let result = answer
                        .await
                        .unwrap_or_else(|_| Err(boxfish_lang::get(CANCELLED).to_string()));
                    if result.is_ok()
                        && let Some(tab) = opened
                    {
                        let _ = cx.update(|window, cx| {
                            app.update(cx, |app, cx| app.back_to_tunnels(&tab, window, cx))
                        });
                    }
                    result
                }
            }
        })
    }
}

impl Boxfish {
    /// The live connection to the host, or a place in line for the one a tab
    /// is making through the usual screen. For tunnels and for installing keys.
    pub(crate) fn session_for(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Lookup> {
        let host = self.store.as_ref()?.host(id)?.clone();
        let live = self
            .live_tab(id, cx)
            .and_then(|tab| tab.read(cx).session().cloned())
            .or_else(|| ssh::active_for(&host));
        if let Some(session) = live {
            return Some(Lookup::Live(session));
        }
        let (send, answer) = oneshot::channel();
        let connecting = self.tabs.iter().position(|tab| {
            let tab = tab.read(cx);
            (matches!(tab.phase, Phase::Connecting) || tab.is_retrying())
                && tab.host.id == id
                && tab.inside.is_none()
                && tab.linked.target() == host.target()
        });
        let opened = match connecting {
            Some(at) => {
                self.show_tab(Some(at), window, cx);
                None
            }
            None => {
                self.connect_to(id, window, cx);
                self.tabs.last().map(Entity::downgrade)
            }
        };
        let tab = match connecting {
            Some(at) => self.tabs.get(at),
            None => self.tabs.last(),
        }?;
        tab.update(cx, |tab, cx| {
            tab.wait_for_session(send);
            tab.hurry(window, cx);
        });
        // It may have been asking before the tunnel came.
        #[cfg(any(target_os = "macos", windows))]
        self.raise_for_question(&tab.clone(), window, cx);
        Some(Lookup::Wait { answer, opened })
    }

    /// The person only came to the connection screen to let a tunnel in.
    fn back_to_tunnels(
        &mut self,
        tab: &WeakEntity<SessionTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.current_tab().map(Entity::downgrade).as_ref() == Some(tab) {
            self.show_tab(None, window, cx);
            self.show_view(View::Tunnels, window, cx);
        }
    }

    /// A list of snippets whose events the window handles. `origin` is the
    /// tab whose terminal it stands beside.
    pub fn new_snippets(
        &mut self,
        view: SnippetView,
        origin: Option<WeakEntity<SessionTab>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Snippets>> {
        let store = self.store.as_ref()?;
        let snippets = cx.new(|cx| Snippets::new(view, store, window, cx));
        self.tab_watch.push(cx.subscribe_in(
            &snippets,
            window,
            move |this, _, event: &SnippetEvent, window, cx| {
                this.on_snippet(origin.as_ref(), event, window, cx)
            },
        ));
        Some(snippets)
    }

    fn on_snippet(
        &mut self,
        origin: Option<&WeakEntity<SessionTab>>,
        event: &SnippetEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SnippetEvent::Dismissed => {
                if let Some(tab) = origin.and_then(WeakEntity::upgrade) {
                    tab.update(cx, |tab, cx| tab.focus_content(window, cx));
                }
            }
            SnippetEvent::Change(change) => {
                if self.store.as_mut().is_some_and(|store| change.apply(store)) {
                    self.hosts_edited(cx);
                    self.save_now(cx);
                }
            }
            SnippetEvent::Paste { host_id, text, .. } => {
                if let Some(tab) = self.terminal_of(origin, host_id, t!("вставлен"), cx) {
                    tab.update(cx, |tab, cx| {
                        tab.show_file(false, window, cx);
                        tab.terminal
                            .update(cx, |terminal, cx| terminal.paste_text(text, cx));
                    });
                }
            }
            SnippetEvent::Run { host_id, command } => {
                if let Some(tab) = self.terminal_of(origin, host_id, t!("выполнен"), cx) {
                    #[cfg(target_os = "macos")]
                    if self.is_guarded(host_id) {
                        return self.run_confirmed(&tab, host_id, command, window, cx);
                    }
                    tab.update(cx, |tab, cx| {
                        tab.show_file(false, window, cx);
                        tab.terminal
                            .update(cx, |terminal, cx| terminal.input(run_bytes(command), cx));
                    });
                }
            }
        }
    }

    /// The terminal a snippet of this host may go to: the one its panel stands
    /// beside, while it is a live shell on that very server.
    pub fn terminal_of(
        &mut self,
        origin: Option<&WeakEntity<SessionTab>>,
        host_id: &HostId,
        done: &str,
        cx: &mut Context<Self>,
    ) -> Option<Entity<SessionTab>> {
        let host = self.store.as_ref()?.host(host_id)?.clone();
        let tab = match origin {
            Some(origin) => origin.upgrade(),
            None => self.live_tab(host_id, cx),
        };
        let reason = match tab {
            Some(tab) => {
                let state = tab.read(cx);
                if state.host.id != *host_id {
                    t!("это терминал другого хоста")
                } else if !state.is_live() {
                    t!("терминал отключён")
                } else if !state
                    .session()
                    .is_some_and(|session| session.matches(&host))
                {
                    t!("вкладка подключена к прежнему адресу хоста, переподключись")
                } else {
                    return Some(tab);
                }
            }
            None => t!("нет открытого терминала"),
        };
        let text = t!("Сниппет не {} на «{}»: {}.", done, host.name, reason);
        self.problem = Some(text.into());
        cx.notify();
        None
    }

    /// Hands the hosts and tunnels as they are now to everything that shows
    /// them: call after any change.
    pub fn sync_tools(&mut self, cx: &mut Context<Self>) {
        let Some(store) = &self.store else {
            return;
        };
        let beside: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|tab| tab.read(cx).side.snippets.clone())
            .collect();
        for view in beside
            .iter()
            .chain(&self.snippets_page)
            .chain(&self.host_snippets)
        {
            view.update(cx, |view, cx| view.set_data(store, cx));
        }
        if let Some(tunnels) = &self.tunnels {
            tunnels.update(cx, |tunnels, cx| tunnels.set_data(store, cx));
        }
    }

    pub fn on_tunnels(&mut self, event: &TunnelsEvent, cx: &mut Context<Self>) {
        let TunnelsEvent::Change(change) = event;
        let Some(store) = &mut self.store else {
            return;
        };
        change.apply(store);
        let saved = store.save_tunnels();
        self.report(saved, cx);
        self.sync_tools(cx);
    }

    /// What each tab shows about the rest of the window: a waiting card and
    /// the tunnels of its host.
    pub fn mark_tabs(&mut self, cx: &mut Context<Self>) {
        let card = !self.agents.read(cx).waiting().is_empty();
        let working: Vec<HostId> = self.tunnels.as_ref().map_or_else(Vec::new, |tunnels| {
            let tunnels = tunnels.read(cx);
            tunnels
                .list()
                .iter()
                .filter(|t| matches!(tunnels.state(&t.id), TunnelState::Working { .. }))
                .map(|t| t.host_id.clone())
                .collect()
        });
        for tab in &self.tabs {
            tab.update(cx, |tab, cx| {
                let tunnels = working.iter().filter(|id| **id == tab.host.id).count();
                if tab.side.card != card || tab.side.tunnels != tunnels {
                    tab.side.card = card;
                    tab.side.tunnels = tunnels;
                    cx.notify();
                }
            });
        }
    }

    /// Names of the tunnels that are on; closing the window turns them off.
    pub fn tunnels_on(&self, cx: &App) -> Vec<String> {
        let Some(tunnels) = &self.tunnels else {
            return Vec::new();
        };
        let tunnels = tunnels.read(cx);
        tunnels
            .list()
            .iter()
            .filter(|tunnel| tunnels.is_on(&tunnel.id))
            .map(|tunnel| t!("«{}»", tunnel.name))
            .collect()
    }
}
