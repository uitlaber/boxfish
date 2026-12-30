//! What only macOS has: the menus of the program, the keys that belong to
//! them, a window that hides instead of closing, leaving by Cmd+Q, and what a
//! second start does with the window of the first.

use crate::{
    app::Boxfish,
    menu_bar::OpenBoxfish,
    single::{
        Claim,
        mac::{Asked, Only},
    },
};
use block2::RcBlock;
use futures::{
    StreamExt as _,
    channel::mpsc::{UnboundedReceiver, unbounded},
    future::{Either, select},
};
use gpui_kit::*;
use objc2::{
    MainThreadMarker,
    rc::Retained,
    runtime::{AnyObject, NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSAlert, NSApplication, NSView, NSWindow, NSWindowDidExitFullScreenNotification,
};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSString};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{ptr::NonNull, time::Duration};

actions!(boxfish, [Quit, Hide, HideOthers, Minimize]);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-m", Minimize, None),
    ]);
}

/// Call after the keys are bound: the menu shows them.
pub fn init(cx: &mut App) {
    // There is only one window. The close button hides it, see `menu_bar`;
    // once it is really closed, Boxfish has nothing left to do.
    cx.set_quit_mode(QuitMode::LastWindowClosed);
    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    set_menus(cx);
}

/// The menus of the program, in the language of now.
pub fn set_menus(cx: &mut App) {
    cx.set_menus([
        Menu::new("Boxfish").items([
            MenuItem::action(t!("Скрыть Boxfish"), Hide),
            MenuItem::action(t!("Скрыть остальные"), HideOthers),
            MenuItem::separator(),
            MenuItem::action(t!("Завершить Boxfish"), Quit),
        ]),
        Menu::new(t!("Окно")).items([MenuItem::action(t!("Свернуть"), Minimize)]),
    ]);
    // GPUI hands the menu of windows to macOS only when its name is English.
    if let Some(main) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(main);
        let bar = app.mainMenu();
        let windows = bar.and_then(|bar| bar.itemArray().lastObject()?.submenu());
        app.setWindowsMenu(windows.as_deref());
    }
}

/// The window is hidden by the close button, or about to be: dropping this
/// calls that off.
pub struct Away(#[allow(dead_code)] Task<()>);

impl Global for Away {}

fn native(window: &Window) -> Option<Retained<NSWindow>> {
    // There is no AppKit off the main thread, as in tests.
    MainThreadMarker::new()?;
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return None;
    };
    // SAFETY: the view of a window GPUI still has, and this is the main thread.
    let view: &NSView = unsafe { handle.ns_view.cast().as_ref() };
    view.window()
}

/// Tells when a window has left full screen, for as long as it is kept.
struct FullScreenExit(Retained<ProtocolObject<dyn NSObjectProtocol>>);

impl FullScreenExit {
    fn watch(window: &NSWindow) -> (Self, UnboundedReceiver<()>) {
        let (send, left) = unbounded();
        let block = RcBlock::new(move |_: NonNull<NSNotification>| {
            let _ = send.unbounded_send(());
        });
        // SAFETY: the object is the window the notification is about, there is
        // no queue, and the block holds only a sender, which may be sent.
        let observer = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(NSWindowDidExitFullScreenNotification),
                Some(window),
                None,
                &block,
            )
        };
        (Self(observer), left)
    }
}

impl Drop for FullScreenExit {
    fn drop(&mut self) {
        let observer: &AnyObject = self.0.as_ref();
        // SAFETY: what `addObserverForName` returned.
        unsafe { NSNotificationCenter::defaultCenter().removeObserver(observer) };
    }
}

/// Takes the window off the screen; nothing in it stops. `then` runs once it
/// is gone.
pub fn hide(window: &Window, cx: &mut App, then: impl FnOnce(&mut App) + 'static) {
    /// Leaving full screen takes about a second. AppKit may also refuse, in
    /// the middle of entering it: then the window stays where it is.
    const LEAVING: Duration = Duration::from_secs(5);

    let native = native(window);
    let mut leaving = None;
    // Hidden in full screen, a window leaves its black space behind.
    if window.is_fullscreen() {
        leaving = native.as_deref().map(FullScreenExit::watch);
        window.toggle_fullscreen();
    }
    // Later, because AppKit calls GPUI back while the window goes.
    let task = cx.spawn(async move |cx| {
        if let Some((_watch, mut left)) = leaving {
            let timeout = cx.background_executor().timer(LEAVING);
            if let Either::Right(_) = select(left.next(), timeout).await {
                cx.update(|cx| cx.remove_global::<Away>());
                return;
            }
        }
        if let Some(native) = native {
            native.orderOut(None);
        }
        cx.update(then);
    });
    cx.set_global(Away(task));
}

/// Brings the window to the person, out of the Dock and out of hiding.
pub fn bring_forward(window: &Window, cx: &mut App) {
    if cx.has_global::<Away>() {
        cx.remove_global::<Away>();
    }
    // Neither is in GPUI. There is no AppKit off the main thread, as in tests.
    if let Some(main) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(main);
        app.unhide(None);
        for native in app.windows() {
            if native.isMiniaturized() {
                native.deminiaturize(None);
            }
        }
    }
    cx.activate(true);
    window.activate_window();
    // macOS may refuse to make a program active that the person did not pick
    // themselves. Its window still comes above the others.
    if let Some(native) = native(window) {
        native.orderFrontRegardless();
    }
}

/// A click on the Dock icon, or a second start from Finder, while no window is
/// on the screen.
pub fn reopen(cx: &mut App) {
    // GPUI calls this outside of any update: what the action puts off would
    // wait for the next one, which an idle Boxfish may not have for long.
    cx.spawn(async |cx| cx.update(|cx| cx.dispatch_action(&OpenBoxfish)))
        .detach();
}

/// Answers for the window even when it is minimized or has no focus.
pub fn watch(window: &Window, app: WeakEntity<Boxfish>, cx: &mut App) {
    let handle = window.window_handle();
    cx.on_action(move |_: &Minimize, cx| {
        // A hidden window would come out of hiding into the Dock.
        if cx.has_global::<Away>() {
            return;
        }
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.minimize_window());
        });
    });
    crate::menu_bar::answer_quit::<Quit>(handle, app, cx, bring_forward);
}

/// Finds out whether this start is the only one with its data, and brings the
/// other one forward when it is not.
pub fn claim() -> Claim<Only> {
    match boxfish_core::store::default_dir() {
        Ok(dir) => crate::single::mac::claim(&dir),
        // Without a folder of data there is nothing two could share.
        Err(_) => Claim::First(Only::default()),
    }
}

/// Later starts that ask for the window.
pub type Questions = UnboundedReceiver<Asked>;

/// Listens from the very beginning: until there is a window the questions wait.
pub fn hear(only: &Only) -> Questions {
    let (send, asked) = unbounded();
    let listening = only.listen(move |question| {
        let _ = send.unbounded_send(question);
    });
    if let Err(error) = listening {
        eprintln!("boxfish: a second start will not find this one: {error}");
    }
    asked
}

/// Brings the window to the person when a later start asks for it.
pub fn answer(mut asked: Questions, window: &Window, cx: &mut App) {
    let handle = window.window_handle();
    cx.spawn(async move |cx| {
        while let Some(question) = asked.next().await {
            // Without its window Boxfish is leaving. Left without an answer,
            // the other one takes its place.
            if handle
                .update(cx, |_, window, cx| bring_forward(window, cx))
                .is_ok()
            {
                question.came();
            }
        }
    })
    .detach();
}

/// Says why no window opens.
pub fn say_stuck() {
    let Some(main) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(main);
    let alert = NSAlert::new(main);
    alert.setMessageText(&NSString::from_str("Boxfish"));
    alert.setInformativeText(&NSString::from_str(t!(
        "Boxfish уже запущен, но не отвечает. Подожди немного; если окно так и не появится, \
         заверши его в программе «Мониторинг системы» и запусти снова."
    )));
    #[allow(deprecated)] // The new way does not come forward by itself.
    app.activateIgnoringOtherApps(true);
    alert.runModal();
}
