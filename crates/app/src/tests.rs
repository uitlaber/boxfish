//! UI tests: the real window content in a headless window.

use crate::{
    app::{Boxfish, View},
    look,
    session::ConnectEnv,
};
use boxfish_agents::AgentsConfig;
use boxfish_core::{
    model::{AgentAccess, Environment, Host},
    store::{Settings, Store},
    theme::built_in,
};
use gpui_kit::{
    AppContext as _, Context, Entity, TestAppContext, Window, WindowHandle, base::Root,
    component::ActiveTheme as _, px, size, test::TestWindowExt as _,
};
use std::{path::Path, time::Duration};

pub struct Opened {
    pub dir: tempfile::TempDir,
    pub window: WindowHandle<Root>,
    pub app: Entity<Boxfish>,
}

pub fn host(id: &str, name: &str, address: &str, group: &str) -> Host {
    let mut host = Host::new(name, address);
    host.id = id.into();
    host.user = "deploy".into();
    host.group = group.into();
    host
}

fn hosts() -> Vec<Host> {
    vec![
        host("shop", "Магазин", "shop.example.com", "Работа"),
        host("stage", "Стенд", "stage.example.com", "Работа"),
        host("pi", "Малинка", "192.0.2.40", ""),
    ]
}

/// What differs between macOS and the other systems: keys and their names.
pub const fn keys(mac: &'static str, other: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        mac
    } else {
        other
    }
}

pub fn open(cx: &mut TestAppContext, hosts: Vec<Host>) -> Opened {
    open_with(cx, hosts, |_| {})
}

pub fn open_with(
    cx: &mut TestAppContext,
    hosts: Vec<Host>,
    settings: impl FnOnce(&mut Settings),
) -> Opened {
    // The SSH tests are woken by the threads of the SSH core.
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        boxfish_terminal::init(cx);
        boxfish_files::init(cx);
        boxfish_tools::init(cx);
        look::init(cx);
        crate::app::bind_keys(cx);
    });
    let dir = tempfile::tempdir().unwrap();
    let (mut store, damaged) = Store::open(dir.path()).unwrap();
    store.hosts = hosts;
    settings(&mut store.settings);
    store.save_hosts().unwrap();
    let home = dir.path().join("ssh");
    std::fs::create_dir_all(&home).unwrap();
    let agents = AgentsConfig {
        listen: None,
        known_hosts: Some(home.join("known_hosts")),
        ssh_dir: Some(home.clone()),
        use_agent: false,
        secrets: None,
        // Nor the bot the user may have connected.
        telegram: None,
        ..AgentsConfig::for_user(Some(dir.path().into()))
    };
    let mut app = None;
    let window = cx.open_window(
        size(px(1180.), px(740.)),
        |window, cx: &mut Context<Root>| {
            let view = cx.new(|cx| {
                let mut app = Boxfish::new(Ok((store, damaged)), agents, window, cx);
                // Nothing of the real user: no ~/.ssh, no agent, no saved passwords.
                app.connect_env = ConnectEnv {
                    known_hosts: Some(home.join("known_hosts")),
                    ssh_dir: Some(home.clone()),
                    use_agent: false,
                    secrets: None,
                    keys: None,
                };
                app
            });
            app = Some(view.clone());
            Root::new(view, window, cx)
        },
    );
    let opened = Opened {
        dir,
        window,
        app: app.unwrap(),
    };
    opened.in_window(cx, |window, cx| window.render_frame(cx));
    opened
}

impl Opened {
    pub fn in_window<R>(
        &self,
        cx: &mut TestAppContext,
        run: impl FnOnce(&mut Window, &mut gpui_kit::App) -> R,
    ) -> R {
        cx.update_window(self.window.into(), |_, window, cx| run(window, cx))
            .unwrap()
    }

    pub fn read<R>(&self, cx: &mut TestAppContext, read: impl FnOnce(&Boxfish) -> R) -> R {
        self.app.read_with(cx, |app, _| read(app))
    }

    pub fn selected(&self, cx: &mut TestAppContext) -> Option<String> {
        self.read(cx, |app| app.selected.clone())
    }

    /// Lets the delayed save happen and reads what reached the disk.
    pub fn saved(&self, cx: &mut TestAppContext, file: &str) -> String {
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        std::fs::read_to_string(self.dir.path().join(file)).unwrap_or_default()
    }

    pub fn replace_text(&self, cx: &mut TestAppContext, id: &'static str, text: &str) {
        self.in_window(cx, |window, cx| {
            window.click(id, cx);
            window.press("secondary-a", cx);
            window.press("backspace", cx);
            window.input(text, cx);
        });
        cx.run_until_parked();
    }
}

#[gpui_kit::test]
fn the_logo_takes_the_room_of_the_buttons_in_full_screen(cx: &mut TestAppContext) {
    let opened = open(cx, Vec::new());
    // No frame is asked for here: the bar has to redraw by itself.
    let left = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        opened.in_window(cx, |window, _| window.find("home").bounds().left())
    };
    let windowed = px(if cfg!(target_os = "macos") { 80. } else { 0. });
    assert_eq!(left(cx), windowed);
    opened.in_window(cx, |window, _| window.toggle_fullscreen());
    assert_eq!(left(cx), px(0.));
    opened.in_window(cx, |window, _| window.toggle_fullscreen());
    assert_eq!(left(cx), windowed);
}

#[gpui_kit::test]
fn selects_with_mouse_keys_and_search(cx: &mut TestAppContext) {
    let opened = open(cx, hosts());
    assert_eq!(opened.selected(cx).as_deref(), Some("shop"));

    opened.in_window(cx, |window, cx| {
        assert_eq!(window.find("host-shop").selected(), Some(true));
        window.click("host-pi", cx);
        assert_eq!(window.find("host-pi").selected(), Some(true));
        assert_eq!(window.find("host-shop").selected(), Some(false));
        assert_eq!(window.find("host-address").value(), Some("192.0.2.40"));
        window.press("up", cx);
        assert_eq!(window.find("host-stage").selected(), Some(true));
        window.press("up", cx);
        window.press("up", cx);
        assert_eq!(window.find("host-shop").selected(), Some(true));
        window.press("down", cx);
        assert_eq!(window.find("host-name").value(), Some("Стенд"));

        window.press(keys("cmd-f", "ctrl-f"), cx);
        assert_eq!(window.find("search").focused(), Some(true));
        window.input("малин", cx);
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        // The selection follows the only host left in the list.
        assert_eq!(window.find("host-pi").selected(), Some(true));
        assert!(window.try_find("host-shop").is_none());
        assert!(window.try_find("host-stage").is_none());
    });

    opened.replace_text(cx, "search", "нет такого");
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("host-pi").is_none());
        assert!(window.try_find("add-typed").is_none());
    });
    opened.replace_text(cx, "search", "root@new.example.com:2200");
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("add-typed", cx);
    });
    cx.run_until_parked();
    let added = opened.read(cx, |app| app.selected_host().cloned()).unwrap();
    assert_eq!(added.target(), "root@new.example.com:2200");
}

#[gpui_kit::test]
fn edits_are_saved_without_a_button(cx: &mut TestAppContext) {
    let opened = open(cx, hosts());
    assert!(!opened.saved(cx, "hosts.json").contains("new.example.com"));

    opened.replace_text(cx, "host-address", "new.example.com");
    opened.replace_text(cx, "host-name", "Витрина");
    assert_eq!(
        opened.read(cx, |app| app.selected_host().unwrap().address.clone()),
        "new.example.com"
    );
    let file = opened.saved(cx, "hosts.json");
    assert!(file.contains("new.example.com") && file.contains("Витрина"));
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        assert_eq!(window.find("host-shop").label(), Some("Витрина"));
    });

    // A wrong port and an empty name are shown but never stored.
    opened.replace_text(cx, "host-port", "70000");
    opened.replace_text(cx, "host-name", "");
    let host = opened.read(cx, |app| app.selected_host().cloned()).unwrap();
    assert_eq!((host.port, host.name.as_str()), (22, "Витрина"));
    opened.replace_text(cx, "host-port", "2222");
    assert!(opened.saved(cx, "hosts.json").contains("2222"));

    let (reopened, _) = Store::open(opened.dir.path()).unwrap();
    let saved = reopened.host("shop").unwrap();
    assert_eq!(saved.target(), "deploy@new.example.com:2222");
}

#[gpui_kit::test]
fn production_keeps_agents_asking(cx: &mut TestAppContext) {
    let opened = open(cx, hosts());
    // Tall enough for the whole card: the last choices are below the fold.
    cx.simulate_window_resize(opened.window.into(), size(px(1180.), px(900.)));
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| window.render_frame(cx));
    let access = |opened: &Opened, cx: &mut TestAppContext| {
        opened.read(cx, |app| {
            let host = app.selected_host().unwrap();
            (host.environment, host.agent_access())
        })
    };
    opened.in_window(cx, |window, cx| window.within("agents").click(2usize, cx));
    assert_eq!(
        access(&opened, cx),
        (Environment::Normal, AgentAccess::Allow)
    );
    opened.in_window(cx, |window, cx| {
        window.within("environment").click(2usize, cx)
    });
    assert_eq!(
        access(&opened, cx),
        (Environment::Production, AgentAccess::Ask)
    );
    opened.in_window(cx, |window, cx| window.within("agents").click(2usize, cx));
    assert_eq!(
        access(&opened, cx),
        (Environment::Production, AgentAccess::Ask)
    );
    opened.in_window(cx, |window, cx| window.within("agents").click(0usize, cx));
    assert_eq!(
        access(&opened, cx),
        (Environment::Production, AgentAccess::None)
    );
}

#[gpui_kit::test]
fn delete_asks_first(cx: &mut TestAppContext) {
    let opened = open(cx, hosts());
    opened.in_window(cx, |window, cx| {
        window.click("host-stage", cx);
        window.press("delete", cx);
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("cancel", cx);
    });
    cx.run_until_parked();
    assert_eq!(
        opened.read(cx, |app| app.store.as_ref().unwrap().hosts.len()),
        3
    );

    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("host-stage", cx);
        window.press("delete", cx);
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    });
    cx.run_until_parked();
    assert_eq!(opened.selected(cx).as_deref(), Some("pi"));
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("host-stage").is_none());
    });
    let file = opened.saved(cx, "hosts.json");
    assert!(!file.contains("stage.example.com") && file.contains("shop.example.com"));
}

#[gpui_kit::test]
fn an_empty_list_offers_to_add(cx: &mut TestAppContext) {
    let opened = open(cx, Vec::new());
    assert_eq!(opened.selected(cx), None);
    opened.in_window(cx, |window, cx| window.click("add-first", cx));
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        // The address is what a new host lacks, so typing goes there.
        assert_eq!(window.find("host-address").focused(), Some(true));
        window.input("203.0.113.7", cx);
    });
    cx.run_until_parked();
    assert!(opened.saved(cx, "hosts.json").contains("203.0.113.7"));
}

#[gpui_kit::test]
fn hosts_come_from_an_ssh_config(cx: &mut TestAppContext) {
    let opened = open(cx, hosts());
    let home = opened.dir.path().join("home");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    let config = home.join(".ssh").join("config");
    std::fs::write(
        &config,
        "Host web\n  HostName web.example.com\n  User deploy\n  Port 2200\n\
         Host shop\n  HostName shop.example.com\n  User deploy\n\
         Host *\n  ServerAliveInterval 30\n",
    )
    .unwrap();
    let import = |opened: &Opened, cx: &mut TestAppContext, path: &Path| {
        let app = opened.app.clone();
        opened.in_window(cx, |window, cx| {
            app.update(cx, |app, cx| app.import_ssh_file(path, &home, window, cx))
        });
        opened.read(cx, |app| app.store.as_ref().unwrap().hosts.len())
    };
    // `shop` is already in the list, so only `web` is new.
    assert_eq!(import(&opened, cx, &config), 4);
    assert_eq!(import(&opened, cx, &config), 4);
    assert_eq!(import(&opened, cx, &home.join("missing")), 4);
    assert!(opened.read(cx, |app| app.problem.is_none()));
    assert!(opened.saved(cx, "hosts.json").contains("web.example.com"));
}

#[gpui_kit::test]
fn themes_change_the_whole_window(cx: &mut TestAppContext) {
    let opened = open(cx, hosts());
    let background = |opened: &Opened, cx: &mut TestAppContext| {
        opened.in_window(cx, |_, cx| cx.theme().background)
    };
    let themes = built_in();
    let color = |id: &str| {
        look::hsla(
            themes
                .iter()
                .find(|t| t.id == id)
                .unwrap()
                .colors
                .background,
        )
    };
    assert_eq!(background(&opened, cx), color("dracula"));

    opened.in_window(cx, |window, cx| {
        window.click("nav-settings", cx);
        window.click("theme-nord", cx);
        assert_eq!(window.find("theme-nord").selected(), Some(true));
        assert_eq!(window.find("theme-dracula").selected(), Some(false));
    });
    assert_eq!(background(&opened, cx), color("nord"));
    assert!(opened.saved(cx, "settings.json").contains("\"nord\""));

    // A copy opens in the editor; its colours apply while typing.
    opened.in_window(cx, |window, cx| window.click("copy-theme", cx));
    cx.run_until_parked();
    assert!(opened.read(cx, |app| app.editor.is_some()));
    opened.replace_text(cx, "code-bg", "#102030");
    assert_eq!(
        background(&opened, cx),
        look::hsla(boxfish_core::theme::Color::hex(0x102030))
    );
    opened.replace_text(cx, "code-bg", "#12");
    assert_eq!(
        background(&opened, cx),
        look::hsla(boxfish_core::theme::Color::hex(0x102030))
    );
    opened.replace_text(cx, "theme-name", "Ночная");
    let file = opened.saved(cx, "themes.json");
    assert!(file.contains("Ночная") && file.contains("#102030"));

    // Export, delete and import bring the same theme back.
    let exported = opened.dir.path().join("theme.json");
    let mine = opened.read(cx, |app| app.editor.as_ref().unwrap().theme.clone());
    std::fs::write(&exported, mine.export()).unwrap();
    opened.in_window(cx, |window, cx| {
        window.click("close-editor", cx);
        window.click("delete-theme", cx);
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        window.click("ok", cx);
    });
    cx.run_until_parked();
    assert_eq!(background(&opened, cx), color("dracula"));
    assert!(!opened.saved(cx, "themes.json").contains("Ночная"));
    let app = opened.app.clone();
    opened.in_window(cx, |window, cx| {
        app.update(cx, |app, cx| app.import_theme_file(&exported, window, cx))
    });
    assert_eq!(
        background(&opened, cx),
        look::hsla(boxfish_core::theme::Color::hex(0x102030))
    );
    assert!(opened.saved(cx, "themes.json").contains("Ночная"));
}

#[gpui_kit::test]
fn follows_the_system_and_resizes_the_terminal_font(cx: &mut TestAppContext) {
    let opened = open(cx, hosts());
    opened.in_window(cx, |window, cx| {
        window.click("nav-settings", cx);
        // The test window is light.
        window.click("follow-system", cx);
        assert_eq!(window.find("theme-boxfish-light").selected(), Some(true));
        window.click("follow-system", cx);
        assert_eq!(window.find("theme-dracula").selected(), Some(true));

        window.click("section-terminal", cx);
        assert_eq!(window.find("font-size").label(), Some("13 px"));
        window.click("larger", cx);
        assert_eq!(window.find("font-size").label(), Some("14 px"));
        for _ in 0..10 {
            window.click("larger", cx);
        }
        assert_eq!(window.find("font-size").label(), Some("20 px"));
    });
    assert!(
        opened
            .saved(cx, "settings.json")
            .contains("\"terminal_font_size\": 20")
    );
    assert!(
        opened
            .saved(cx, "settings.json")
            .contains("\"agent_replies\": true")
    );
    opened.in_window(cx, |window, cx| {
        window.click("section-agents", cx);
        window.click("agent-replies", cx);
    });
    let kept = opened
        .saved(cx, "settings.json")
        .contains("\"agent_replies\": true");
    assert_eq!(kept, !boxfish_mcp::REPLIES_SAVED);
    assert!(opened.read(cx, |app| app.view == View::Settings));
}

#[gpui_kit::test]
fn the_logo_marks_home_the_empty_list_and_about(cx: &mut TestAppContext) {
    let opened = open(cx, Vec::new());
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("empty-logo").is_some());
        assert_eq!(window.find("home").label(), Some("Хосты"));
        window.click("nav-settings", cx);
        window.click("section-about", cx);
    });
    cx.run_until_parked();
    opened.in_window(cx, |window, cx| {
        window.render_frame(cx);
        let version = window.find("about-version");
        assert_eq!(
            version.label(),
            Some(concat!("Версия ", env!("CARGO_PKG_VERSION")))
        );
        // The logo button still leads back.
        window.click("home", cx);
    });
    cx.run_until_parked();
    assert!(opened.read(cx, |app| app.view == View::Hosts));
}

#[gpui_kit::test]
async fn the_language_changes_at_once(cx: &mut TestAppContext) {
    use boxfish_lang::{Here, Language};
    // The tests beside this one stay Russian.
    let _here = Here::new(Language::Russian);
    let opened = open(cx, hosts());
    let label = |cx: &mut TestAppContext, id: &'static str| {
        opened.in_window(cx, |window, cx| {
            window.render_frame(cx);
            window.find(id).label().unwrap_or_default().to_string()
        })
    };
    let choose = |cx: &mut TestAppContext, downs: usize| {
        crate::tools_tests::click(&opened, cx, "language");
        for _ in 0..downs {
            crate::tools_tests::press(&opened, cx, "down");
        }
        crate::tools_tests::press(&opened, cx, "enter");
    };
    opened.in_window(cx, |_, cx| {
        opened.app.update(cx, |app, cx| {
            app.view = View::Settings;
            cx.notify();
        })
    });
    assert_eq!(label(cx, "section-look"), "Внешний вид");

    // System, Russian, English.
    choose(cx, 3);
    assert_eq!(boxfish_lang::language(), Language::English);
    assert_eq!(label(cx, "section-look"), "Appearance");
    assert_eq!(label(cx, "language"), "Language: English");
    assert!(
        opened
            .saved(cx, "settings.json")
            .contains(r#""language": "en""#)
    );

    choose(cx, 2);
    assert_eq!(label(cx, "section-look"), "Внешний вид");
    assert!(
        opened
            .saved(cx, "settings.json")
            .contains(r#""language": "ru""#)
    );

    choose(cx, 1);
    assert_eq!(boxfish_lang::language(), Language::of_system());
    assert!(
        opened
            .saved(cx, "settings.json")
            .contains(r#""language": """#)
    );
}
