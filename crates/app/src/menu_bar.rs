//! The icon of Boxfish in the menu bar of the Mac and by the clock of
//! Windows. While it is there, the close button only hides the window: shells,
//! tunnels and agents go on.
//!
//! The menu is plain data, [`Entry`]. AppKit gets what has changed in it,
//! Windows builds its menu from it when asked (see `tray`). Its items send the
//! same actions as the menu of the Dock icon.

#[cfg(target_os = "macos")]
use crate::mac::{Away, Quit, bring_forward, hide};
#[cfg(windows)]
use crate::tray::{Away, Icon, Quit, bring_forward, hide};
use crate::{
    app::Boxfish,
    recent::{NewConnection, OpenRecent, cut, menu_title, recent_hosts},
    session::SessionTab,
};
use boxfish_core::model::HostId;
use boxfish_tools::TunnelState;
#[cfg(target_os = "macos")]
use futures::channel::mpsc::UnboundedSender;
use futures::{StreamExt as _, channel::mpsc::unbounded};
use gpui_kit::*;
#[cfg(target_os = "macos")]
use objc2::{
    AnyThread as _, DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained, runtime::AnyObject, sel,
};
#[cfg(target_os = "macos")]
use objc2_app_kit::{
    NSAccessibility as _, NSCellImagePosition, NSControlStateValueOn, NSImage, NSMenu, NSMenuItem,
    NSPopover, NSPopoverBehavior, NSStatusBar, NSStatusItem, NSTextField,
    NSVariableStatusItemLength, NSView, NSViewController,
};
#[cfg(target_os = "macos")]
use objc2_foundation::{NSData, NSObject, NSPoint, NSRect, NSRectEdge, NSSize, NSString};

actions!(boxfish, [OpenBoxfish]);

/// A tunnel picked in the menu: on if it is off, and the other way round.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = boxfish, no_json)]
pub struct SwitchTunnel(pub String);

#[cfg(target_os = "macos")]
const HINT: &str = mark!(
    "Boxfish продолжает работать: терминалы, туннели и агенты не прервались. \
    Открыть окно или завершить программу можно в меню этого значка."
);

/// The tag of the notification that says where Boxfish went.
#[cfg(windows)]
const STILL_HERE: &str = "still-here";

/// What an item of the menu does.
#[derive(Debug, Clone, PartialEq)]
pub enum Pick {
    Window,
    Tunnel(String),
    Host(HostId),
    NewConnection,
    Quit,
}

impl Pick {
    pub fn action(self) -> Box<dyn Action> {
        match self {
            Self::Window => Box::new(OpenBoxfish),
            Self::Tunnel(id) => Box::new(SwitchTunnel(id)),
            Self::Host(id) => Box::new(OpenRecent(id)),
            Self::NewConnection => Box::new(NewConnection),
            Self::Quit => Box::new(Quit),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Line,
    Item {
        title: String,
        checked: bool,
        /// `None` is a heading, or something that cannot be picked.
        pick: Option<Pick>,
    },
}

impl Entry {
    fn item(title: impl Into<String>, pick: impl Into<Option<Pick>>) -> Self {
        Self::Item {
            title: title.into(),
            checked: false,
            pick: pick.into(),
        }
    }
}

/// What the menu bar shows now.
#[derive(Default)]
pub struct MenuBar {
    pub entries: Vec<Entry>,
    /// What the icon says to VoiceOver and under the pointer.
    pub name: String,
    /// The icon was made. The tests have none and only say so.
    pub present: bool,
    icon: Option<Icon>,
    /// The person was told that closing the window is not leaving.
    pub told: bool,
    /// Tunnels turned on from the menu: a question about them brings the
    /// window forward.
    wanted: Vec<String>,
}

impl MenuBar {
    /// Without an icon a hidden window would be hard to find.
    fn stands(&self) -> bool {
        self.present && self.icon.as_ref().is_none_or(Icon::stands)
    }

    fn show(&mut self, entries: Vec<Entry>, waiting: usize) {
        let name = match waiting {
            0 => "Boxfish".to_string(),
            n => format!("Boxfish, {}", requests(n)),
        };
        if let Some(icon) = &self.icon {
            if entries != self.entries {
                icon.change(&self.entries, &entries);
            }
            // Compared as a text: another language has other words for it.
            if name != self.name {
                icon.show_waiting(waiting, &name);
            }
        }
        self.entries = entries;
        self.name = name;
    }
}

/// The AppKit side. It exists on the main thread alone.
#[cfg(target_os = "macos")]
struct Icon {
    item: Retained<NSStatusItem>,
    menu: Retained<NSMenu>,
    hint: Retained<NSPopover>,
    picks: UnboundedSender<Pick>,
    main: MainThreadMarker,
}

#[cfg(target_os = "macos")]
struct Target {
    pick: Pick,
    picks: UnboundedSender<Pick>,
}

#[cfg(target_os = "macos")]
define_class!(
    // SAFETY: NSObject asks nothing of its subclasses, and there is no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Target]
    struct PickTarget;

    impl PickTarget {
        // SAFETY: the signature of an action: one object, nothing returned.
        #[unsafe(method(pick:))]
        fn pick(&self, _sender: Option<&AnyObject>) {
            let target = self.ivars();
            let _ = target.picks.unbounded_send(target.pick.clone());
        }
    }
);

#[cfg(target_os = "macos")]
impl Icon {
    fn stands(&self) -> bool {
        self.item.isVisible()
    }

    fn new(picks: UnboundedSender<Pick>) -> Option<Self> {
        let main = MainThreadMarker::new()?;
        let png = NSData::with_bytes(include_bytes!("../assets/logo/menu-bar.png"));
        let image = NSImage::initWithData(NSImage::alloc(), &png)?;
        image.setSize(NSSize::new(18., 18.));
        // The system paints it to suit the bar, light or dark.
        image.setTemplate(true);

        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        let button = item.button(main)?;
        button.setImage(Some(&image));
        button.setImagePosition(NSCellImagePosition::ImageLeft);
        let menu = NSMenu::new(main);
        menu.setAutoenablesItems(false);
        item.setMenu(Some(&menu));
        let hint = NSPopover::new(main);
        // Any click elsewhere puts it away.
        hint.setBehavior(NSPopoverBehavior::Transient);
        Some(Self {
            item,
            menu,
            hint,
            picks,
            main,
        })
    }

    /// The number stands beside the icon, so that it does not depend on colour.
    fn show_waiting(&self, waiting: usize, name: &str) {
        let Some(button) = self.item.button(self.main) else {
            return;
        };
        let number = match waiting {
            0 => String::new(),
            n => n.to_string(),
        };
        button.setTitle(&NSString::from_str(&number));
        let name = NSString::from_str(name);
        button.setToolTip(Some(&name));
        button.setAccessibilityLabel(Some(&name));
    }

    /// Replaces only what differs: the menu may be open right now.
    fn change(&self, old: &[Entry], new: &[Entry]) {
        let same = |(a, b): &(&Entry, &Entry)| a == b;
        let head = old.iter().zip(new).take_while(same).count();
        let tail = old[head..].iter().rev();
        let tail = tail.zip(new[head..].iter().rev()).take_while(same).count();
        for _ in head..old.len() - tail {
            self.menu.removeItemAtIndex(head as isize);
        }
        for (at, entry) in new.iter().enumerate().take(new.len() - tail).skip(head) {
            self.menu
                .insertItem_atIndex(&self.native(entry), at as isize);
        }
    }

    fn native(&self, entry: &Entry) -> Retained<NSMenuItem> {
        let Entry::Item {
            title,
            checked,
            pick,
        } = entry
        else {
            return NSMenuItem::separatorItem(self.main);
        };
        let item = NSMenuItem::new(self.main);
        item.setTitle(&NSString::from_str(title));
        item.setEnabled(pick.is_some());
        if *checked {
            item.setState(NSControlStateValueOn);
        }
        if let Some(pick) = pick.clone() {
            let picks = self.picks.clone();
            let target = PickTarget::alloc(self.main).set_ivars(Target { pick, picks });
            // SAFETY: `init` of NSObject, with its usual signature.
            let target: Retained<PickTarget> = unsafe { msg_send![super(target), init] };
            // SAFETY: the target answers `pick:`. The item does not keep its
            // target alive, but does keep the represented object.
            unsafe {
                item.setAction(Some(sel!(pick:)));
                item.setTarget(Some(&target));
                item.setRepresentedObject(Some(&target));
            }
        }
        item
    }

    /// Says under the icon that Boxfish is still here. Unlike a notification
    /// it needs no permission, which nobody has given at the first start.
    fn tell(&self) -> bool {
        let Some(button) = self.item.button(self.main) else {
            return false;
        };
        // AppKit throws for a view outside any window.
        if button.window().is_none() {
            return false;
        }
        write_hint(&self.hint, self.main);
        let edge = NSRectEdge::MinY;
        self.hint
            .showRelativeToRect_ofView_preferredEdge(button.bounds(), &button, edge);
        true
    }
}

/// Writes the hint in the language of now and makes it as large as its text.
#[cfg(target_os = "macos")]
fn write_hint(hint: &NSPopover, main: MainThreadMarker) {
    const WIDTH: f64 = 280.;
    const MARGIN: f64 = 14.;
    let label =
        NSTextField::wrappingLabelWithString(&NSString::from_str(boxfish_lang::get(HINT)), main);
    let text = label.sizeThatFits(NSSize::new(WIDTH, 1000.));
    label.setFrame(NSRect::new(
        NSPoint::new(MARGIN, MARGIN),
        NSSize::new(WIDTH, text.height),
    ));
    let size = NSSize::new(WIDTH + 2. * MARGIN, text.height + 2. * MARGIN);
    let view = NSView::initWithFrame(NSView::alloc(main), NSRect::new(NSPoint::new(0., 0.), size));
    view.addSubview(&label);
    let controller = NSViewController::new(main);
    controller.setView(&view);
    hint.setContentViewController(Some(&controller));
    hint.setContentSize(size);
}

/// Answers the item that ends Boxfish, `Q` being its action on this system.
pub fn answer_quit<Q: Action>(
    handle: AnyWindowHandle,
    app: WeakEntity<Boxfish>,
    cx: &mut App,
    forward: fn(&Window, &mut App),
) {
    cx.on_action(move |_: &Q, cx| {
        let app = app.clone();
        // The window that got the key is busy until the key is handled.
        cx.defer(move |cx| {
            let answered = handle.update(cx, |_, window, cx| {
                let leave = app.update(cx, |app, cx| app.may_close_window(window, cx));
                match leave.unwrap_or(true) {
                    true => window.remove_window(),
                    // The question is in the window, which may be hidden.
                    false => forward(window, cx),
                }
            });
            if answered.is_err() {
                cx.quit();
            }
        });
    });
}

fn requests(waiting: usize) -> String {
    t!("запросы агентов: {waiting}", waiting = waiting)
}

/// Puts the icon up, keeps its menu in step and answers its items.
pub fn watch(
    app: &mut Boxfish,
    window: &mut Window,
    cx: &mut Context<Boxfish>,
) -> [Subscription; 2] {
    let (picks, mut picked) = unbounded::<Pick>();
    // The tests have no icon of the system and only say there is one.
    app.menu_bar.icon = if cfg!(all(test, windows)) {
        None
    } else {
        Icon::new(picks)
    };
    app.menu_bar.present = app.menu_bar.icon.is_some();
    // AppKit calls from the middle of its own work, so the answer waits here.
    cx.spawn(async move |_, cx| {
        while let Some(pick) = picked.next().await {
            cx.update(|cx| cx.dispatch_action(&*pick.action()));
        }
    })
    .detach();

    let handle = window.window_handle();
    App::on_action(cx, move |_: &OpenBoxfish, cx: &mut App| {
        // The window may be busy with the action.
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| bring_forward(window, cx));
        });
    });
    let weak = cx.weak_entity();
    App::on_action(cx, move |picked: &SwitchTunnel, cx: &mut App| {
        let (id, weak) = (picked.0.clone(), weak.clone());
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                let _ = weak.update(cx, |app, cx| app.switch_from_menu(id, window, cx));
            });
        });
    });

    #[cfg(windows)]
    {
        crate::recent::answer(window, cx, bring_forward);
        answer_quit::<Quit>(handle, cx.weak_entity(), cx, bring_forward);
        // Gone with the program, not when the pointer next passes over it.
        cx.on_app_quit(|app, _| {
            app.menu_bar.icon = None;
            async {}
        })
        .detach();
    }

    app.sync_menu_bar(cx);
    [
        cx.observe_self(|app, cx| app.sync_menu_bar(cx)),
        // The window is back, and the hint has nothing more to say.
        cx.observe_global::<Away>(|_app, _cx| {
            #[cfg(target_os = "macos")]
            if let Some(icon) = &_app.menu_bar.icon
                && !_cx.has_global::<Away>()
            {
                icon.hint.close();
            }
            #[cfg(windows)]
            if !_cx.has_global::<Away>() {
                _cx.dismiss_system_notification(STILL_HERE).detach();
            }
        }),
    ]
}

impl Boxfish {
    fn sync_menu_bar(&mut self, cx: &mut Context<Self>) {
        let waiting = self.agents.read(cx).waiting().len();
        let mut entries = Vec::new();
        if waiting > 0 {
            // Opens the window, where the card is over any screen. What the
            // agent asks for is not said here.
            let title = crate::app::capitalized(&requests(waiting));
            entries.extend([Entry::item(title, Pick::Window), Entry::Line]);
        }
        if let Some(tunnels) = &self.tunnels {
            let tunnels = tunnels.read(cx);
            if !tunnels.list().is_empty() {
                entries.push(Entry::item(t!("Туннели"), None));
            }
            entries.extend(tunnels.list().iter().map(|tunnel| {
                let state = tunnels.state(&tunnel.id);
                let name = cut(&tunnel.name);
                Entry::Item {
                    title: match state {
                        TunnelState::Off | TunnelState::Working { .. } => name,
                        TunnelState::Connecting => t!("{name} — подключается…", name = name),
                        TunnelState::Failed(_) => t!("{name} — ошибка", name = name),
                    },
                    checked: matches!(state, TunnelState::Working { .. }),
                    // As on the page: nowhere to connect without the host.
                    pick: tunnels
                        .host(&tunnel.host_id)
                        .map(|_| Pick::Tunnel(tunnel.id.clone())),
                }
            }));
            if !tunnels.list().is_empty() {
                entries.push(Entry::Line);
            }
        }
        let hosts = self
            .store
            .iter()
            .flat_map(|store| recent_hosts(&store.hosts));
        let hosts: Vec<Entry> = hosts
            .map(|host| Entry::item(menu_title(host), Pick::Host(host.id.clone())))
            .collect();
        if !hosts.is_empty() {
            entries.push(Entry::item(t!("Недавние хосты"), None));
            entries.extend(hosts);
            entries.push(Entry::Line);
        }
        entries.extend([
            Entry::item(t!("Новое подключение…"), Pick::NewConnection),
            Entry::item(t!("Открыть Boxfish"), Pick::Window),
            Entry::Line,
            Entry::item(t!("Завершить Boxfish"), Pick::Quit),
        ]);
        self.menu_bar.show(entries, waiting);
    }

    /// The close button of the window. Returns whether the window was hidden;
    /// without the icon closing it is leaving, as elsewhere.
    pub fn put_away(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let chosen = self
            .store
            .as_ref()
            .is_none_or(|store| store.settings.keep_running);
        // The choice is offered on Windows alone.
        if !self.menu_bar.stands() || (cfg!(windows) && !chosen) {
            return false;
        }
        let app = cx.weak_entity();
        hide(window, cx, move |cx| {
            let _ = app.update(cx, |app, cx| app.tell_once(cx));
        });
        true
    }

    /// The first time ever, explains where Boxfish went.
    fn tell_once(&mut self, cx: &mut Context<Self>) {
        let told = self
            .store
            .as_ref()
            .is_some_and(|s| s.settings.told_it_stays);
        if told || self.menu_bar.told {
            return;
        }
        #[cfg(target_os = "macos")]
        if !self.menu_bar.icon.as_ref().is_none_or(Icon::tell) {
            return;
        }
        #[cfg(windows)]
        cx.show_system_notification(SystemNotification {
            tag: STILL_HERE.into(),
            title: t!("Boxfish продолжает работать").into(),
            body: t!(
                "Терминалы, туннели и агенты не прервались. Открыть окно или завершить \
                 программу можно через значок у часов."
            )
            .into(),
            actions: Vec::new(),
        });
        self.menu_bar.told = true;
        if let Some(store) = &mut self.store {
            store.settings.told_it_stays = true;
            self.settings_changed = true;
            self.save_now(cx);
        }
    }

    fn switch_from_menu(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tunnels) = self.tunnels.clone() else {
            return;
        };
        let on = tunnels.update(cx, |tunnels, cx| {
            tunnels.toggle(&id, window, cx);
            tunnels.is_on(&id)
        });
        self.menu_bar.wanted.retain(|wanted| *wanted != id);
        if on {
            self.menu_bar.wanted.push(id);
        }
    }

    /// Brings the window forward when the connection a tunnel of the menu
    /// waits for asks for a password or about the key of the server.
    pub fn raise_for_question(
        &mut self,
        tab: &Entity<SessionTab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (host, asks) = {
            let tab = tab.read(cx);
            (tab.host.id.clone(), tab.ask.is_some())
        };
        let Some(tunnels) = self.tunnels.as_ref().filter(|_| asks) else {
            return;
        };
        let tunnels = tunnels.read(cx);
        self.menu_bar
            .wanted
            .retain(|id| tunnels.state(id) == TunnelState::Connecting);
        let wanted = |t: &&boxfish_core::model::Tunnel| self.menu_bar.wanted.contains(&t.id);
        if !tunnels
            .list()
            .iter()
            .filter(wanted)
            .any(|t| t.host_id == host)
        {
            return;
        }
        let at = self.tabs.iter().position(|other| other == tab);
        if self.current != at {
            self.show_tab(at, window, cx);
        }
        bring_forward(window, cx);
    }
}
