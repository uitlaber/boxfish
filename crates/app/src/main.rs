#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[macro_use]
extern crate boxfish_lang;

extern crate gpui_kit as gpui;

#[cfg(test)]
mod agents_tests;
mod app;
mod ask;
#[cfg(target_os = "macos")]
mod ask_mac;
mod assets;
mod container;
#[cfg(test)]
mod container_tests;
mod details;
#[cfg(target_os = "macos")]
mod dock;
#[cfg(all(test, target_os = "macos"))]
mod dock_tests;
mod docker;
mod docker_log;
#[cfg(test)]
mod docker_tests;
mod grid;
#[cfg(test)]
mod grid_tests;
mod hide;
mod hosts;
mod hotkeys;
#[cfg(test)]
mod hotkeys_tests;
mod keys_dialogs;
mod keys_install;
mod keys_page;
#[cfg(test)]
mod keys_page_tests;
#[cfg(test)]
mod keys_tests;
mod logs;
#[cfg(test)]
mod logs_tests;
mod look;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(any(target_os = "macos", windows))]
mod menu_bar;
#[cfg(all(test, any(target_os = "macos", windows)))]
mod menu_bar_tests;
#[cfg(test)]
mod names_tests;
mod notifications;
mod palette;
#[cfg(target_os = "macos")]
mod person;
#[cfg(all(test, target_os = "macos"))]
mod person_tests;
#[cfg(test)]
mod real_sshd_tests;
#[cfg(any(target_os = "macos", windows))]
mod recent;
#[cfg(test)]
mod retry_tests;
mod session;
#[cfg(test)]
mod session_tests;
mod settings;
mod side;
#[cfg(any(target_os = "macos", windows))]
mod single;
#[cfg(all(test, any(target_os = "macos", windows)))]
mod single_tests;
mod start;
mod stats;
#[cfg(test)]
mod store_tests;
mod tabs;
#[cfg(test)]
mod tests;
mod tools;
#[cfg(test)]
mod tools_tests;
#[cfg(windows)]
mod tray;
mod widgets;

use app::Boxfish;
use boxfish_agents::AgentsConfig;
#[cfg(any(target_os = "macos", windows))]
use boxfish_core::store::language_in;
use boxfish_core::store::{Store, default_dir};
use gpui_kit::{component::TitleBar, *};
#[cfg(target_os = "macos")]
use mac as system;
#[cfg(any(target_os = "macos", windows))]
use single::Claim;
#[cfg(windows)]
use tray as system;

fn main() -> std::process::ExitCode {
    match start::read(std::env::args_os().skip(1)) {
        start::Start::Window => {}
        // `boxfish mcp` is the relay an agent starts: no window, and stdout
        // carries the protocol, so nothing else may run before it.
        start::Start::Relay => return boxfish_mcp::shim::run(),
        words => return start::answer(&words),
    }
    // One window for one folder of data: a second start brings the first
    // forward and leaves. Held until the program ends.
    #[cfg(any(target_os = "macos", windows))]
    let only = match system::claim() {
        Claim::First(only) => only,
        Claim::Shown => return std::process::ExitCode::SUCCESS,
        Claim::Stuck => {
            let chosen = default_dir().map(|dir| language_in(&dir));
            look::speak(&chosen.unwrap_or_default());
            system::say_stuck();
            return std::process::ExitCode::FAILURE;
        }
    };
    #[cfg(target_os = "macos")]
    window(mac::hear(&only));
    #[cfg(not(target_os = "macos"))]
    window();
    #[cfg(any(target_os = "macos", windows))]
    drop(only);
    std::process::ExitCode::SUCCESS
}

fn window(#[cfg(target_os = "macos")] asked: mac::Questions) {
    let application = gpui_kit::application().with_assets(assets::Assets);
    // A click on the Dock icon while no window is on the screen.
    #[cfg(target_os = "macos")]
    application.on_reopen(mac::reopen);
    application.run(|cx| {
        gpui_kit::init(cx);
        // After the kit: the terminal takes Tab and Ctrl+C back from its root view.
        boxfish_terminal::init(cx);
        boxfish_files::init(cx);
        boxfish_tools::init(cx);
        look::init(cx);
        app::bind_keys(cx);
        // The data may fail to open: the text about it needs a language too.
        look::speak("");
        let opened = default_dir().and_then(Store::open);
        if let Ok((store, _)) = &opened {
            look::speak(&store.settings.language);
        }
        #[cfg(target_os = "macos")]
        mac::init(cx);
        let agents = AgentsConfig {
            use_agent: session::ConnectEnv::default().use_agent,
            ..AgentsConfig::for_user(default_dir().ok())
        };
        // Screenshots by a script do not need the window on the screen.
        let hidden = cfg!(feature = "driver") && std::env::var_os("BOXFISH_OFFSCREEN").is_some();
        if !hidden {
            notifications::init(cx);
        }
        let options = WindowOptions {
            focus: !hidden,
            show: !hidden,
            window_bounds: Some(WindowBounds::centered(None, size(px(1180.), px(740.)), cx)),
            window_min_size: Some(size(px(720.), px(460.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Boxfish".into()),
                // In the middle of our bar, which is taller than the usual one.
                traffic_light_position: Some(point(px(12.), px(12.))),
                ..TitleBar::title_bar_options()
            }),
            ..TitleBar::window_options()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            #[cfg(target_os = "macos")]
            mac::answer(asked, window, cx);
            cx.new(|cx| Boxfish::new(opened, agents, window, cx))
        })
        .detach_and_log_err(cx);
    });
}
