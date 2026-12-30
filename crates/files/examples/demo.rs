//! The file panel and the editor against an SSH server inside this process,
//! filled with invented files. Nothing leaves 127.0.0.1.
//!
//! ```sh
//! cargo run -p boxfish-files --example demo
//! ```
//!
//! For screenshots: `BOXFISH_DEMO_THEME=light`, `BOXFISH_DEMO_WIDTH=240`,
//! `BOXFISH_DEMO_OFFSCREEN=1` (the window is never shown; drive it with the
//! `driver` feature, whose screenshots do not need a visible window).
//! Ctrl+Alt+T starts slow transfers, Ctrl+Alt+E makes the server refuse new
//! files, Ctrl+Alt+D cuts the connection. Ctrl+Alt+O opens the file in a
//! pretended external editor that adds a line, Ctrl+Alt+V shows its versions,
//! Ctrl+Alt+R its rights.
//!
//! `BOXFISH_DEMO_COMPUTER=<folder>` adds the panel of this computer's files,
//! opened at that folder. Point it at a folder of invented files.

extern crate gpui_kit as gpui;

#[path = "../../core/tests/common/mod.rs"]
mod server;

use boxfish_core::model::{AuthMethod, Host};
use boxfish_core::ssh::{self, ConnectEvent, ConnectOptions, Sftp, known_hosts};
use boxfish_core::theme::{Color, Palette, built_in};
use boxfish_core::versions::Versions;
use boxfish_files::{
    ChooseEditor, EditorEvent, ExternalEditor, FilesEvent, FilesPanel, OpenInEditor, Permissions,
    RemoteEditor, ShowVersions, cd_command,
};
use gpui_kit::{
    component::{ActiveTheme as _, Theme, ThemeMode, h_flex, v_flex},
    *,
};
use server::{ServerOptions, TestServer, USER};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const ROOT: &str = "/srv/shop";

fn fill(server: &TestServer) {
    let mut fs = server.state.fs.lock().unwrap();
    for dir in [
        "/srv",
        ROOT,
        "/srv/shop/.git",
        "/srv/shop/cache",
        "/srv/shop/config",
        "/srv/shop/db",
        "/srv/shop/logs",
        "/srv/shop/node_modules",
        "/srv/shop/public",
        "/srv/shop/public/images",
        "/srv/shop/scripts",
        "/srv/shop/src",
        "/srv/shop/src/styles",
        "/srv/shop/tests",
        "/srv/shop/uploads",
    ] {
        fs.add_dir(dir);
    }
    let app = "import { createServer } from \"node:http\";\nimport { cart } from \"./cart\";\n\n\
        // Orders are kept in memory until the database answers.\n\
        export async function start(port: number = 3000): Promise<void> {\n  \
        const server = createServer((request, response) => {\n    \
        if (request.url === \"/health\") {\n      response.end(\"ok\");\n      return;\n    }\n    \
        response.end(JSON.stringify({ items: cart.items, total: cart.total() }));\n  });\n  \
        server.listen(port);\n}\n";
    for (path, contents) in [
        ("src/app.ts", app),
        ("src/cart.tsx", "export const Cart = () => <ul />;\n"),
        (
            "src/server.ts",
            "import { start } from \"./app\";\nvoid start();\n",
        ),
        ("src/styles/main.css", "body {\n  margin: 0;\n}\n"),
        ("tests/cart.test.ts", "test(\"total\", () => {});\n"),
        ("config/nginx.conf", "server {\n    listen 80;\n}\n"),
        ("config/app.json", "{\n  \"name\": \"shop\"\n}\n"),
        ("config/server.pem", "-----BEGIN CERTIFICATE-----\n"),
        ("db/schema.sql", "CREATE TABLE orders (id int);\n"),
        ("logs/app.log", "INFO order 48213 paid\n"),
        ("logs/error.log", "ERROR mail: connection refused\n"),
        (
            "public/index.html",
            "<!doctype html>\n<title>Shop</title>\n",
        ),
        ("public/images/logo.svg", "<svg/>\n"),
        ("scripts/deploy.sh", "#!/bin/sh\nset -e\ngit pull\n"),
        (".env", "PORT=3000\n"),
        (".gitignore", "node_modules\n"),
        ("docker-compose.yml", "services:\n  app:\n    build: .\n"),
        ("Dockerfile", "FROM node:22\nCOPY . .\n"),
        (
            "package.json",
            "{\n  \"name\": \"shop\",\n  \"version\": \"1.4.0\"\n}\n",
        ),
        ("README.md", "# Shop\n\nA made-up project.\n"),
        (
            "very-long-report-about-quarterly-sales-and-returns-final-v2.csv",
            "id;sum\n",
        ),
    ] {
        fs.add_file(&format!("{ROOT}/{path}"), contents.as_bytes());
    }
    fs.add_file(
        "/srv/shop/public/images/hero.png",
        &[0x89, b'P', b'N', b'G', 0, 0],
    );
    fs.add_file("/srv/shop/db/backup.sql.gz", &vec![7; 6 * 1024 * 1024]);
    // Changed at different times, for looking at the order.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let now = now.unwrap().as_secs() as u32;
    let paths: Vec<String> = fs.nodes.keys().cloned().collect();
    for (at, path) in paths.into_iter().enumerate() {
        let hours = (at as u32 * 7) % 31;
        fs.times.insert(path, now - hours * hours * 3_600);
    }
    // The test server sends a listing in one packet, which limits its size;
    // real servers send batches.
    for n in 0..2_000 {
        fs.add_file(&format!("{ROOT}/cache/page-{n:05}.html"), b"<p>");
    }
}

/// Passes bytes to the server slowly, so that transfers can be seen running.
fn throttle(target: u16, slow: Arc<AtomicBool>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let pump = move |mut from: TcpStream, mut to: TcpStream, slow: Arc<AtomicBool>| {
        std::thread::spawn(move || {
            let mut buffer = [0; 16 * 1024];
            while let Ok(read @ 1..) = from.read(&mut buffer) {
                if slow.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(40));
                }
                if to.write_all(&buffer[..read]).is_err() {
                    break;
                }
            }
            let _ = to.shutdown(std::net::Shutdown::Both);
        });
    };
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let Ok(server) = TcpStream::connect(("127.0.0.1", target)) else {
                continue;
            };
            let (c, s) = (client.try_clone().unwrap(), server.try_clone().unwrap());
            pump(client, server, slow.clone());
            pump(s, c, slow.clone());
        }
    });
    port
}

fn connect(server: &TestServer, port: u16, dir: &std::path::Path) -> Sftp {
    let known = dir.join("known_hosts");
    let key = server.state.options.host_keys[0].public_key();
    known_hosts::learn(&known, "127.0.0.1", port, key).unwrap();
    let mut host = Host::new("demo", "127.0.0.1");
    host.port = port;
    host.user = USER.into();
    host.auth = AuthMethod::Password;
    let options = ConnectOptions {
        password: Some("correct horse".into()),
        known_hosts: Some(known),
        ssh_dir: Some(dir.join("ssh")),
        use_agent: false,
        detect_os: false,
        ..ConnectOptions::default()
    };
    let mut connecting = ssh::connect(&host, options);
    let session = loop {
        match connecting.events.recv_blocking() {
            Some(ConnectEvent::Connected(connected)) => break connected.session,
            Some(ConnectEvent::Failed(error)) => panic!("{error}"),
            Some(_) => {}
            None => panic!("the connection ended without a result"),
        }
    };
    session.sftp().wait().unwrap()
}

/// The part of the application's theme mapping the panel and editor use.
fn apply(p: &Palette, cx: &mut App) {
    let hsla = |c: Color| Hsla::from(rgb(c.to_u32()));
    let dark = p.background.is_dark();
    Theme::update(cx, |theme| {
        theme.mode = if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
    });
    Theme::update(cx, |theme| {
        theme.radius = px(6.);
        theme.radius_lg = px(10.);
        theme.mono_font_family = "Cascadia Mono".into();
        let t = &mut theme.colors;
        t.background = hsla(p.background);
        t.foreground = hsla(p.text);
        t.border = hsla(p.line);
        t.input = hsla(p.line);
        t.muted = hsla(p.raised);
        t.muted_foreground = hsla(p.text_dim);
        t.popover = hsla(p.raised);
        t.popover_foreground = hsla(p.text);
        t.accent = hsla(p.selection);
        t.accent_foreground = hsla(p.text);
        t.ring = hsla(p.accent);
        t.caret = hsla(p.accent);
        t.selection = hsla(p.accent).opacity(0.35);
        t.progress_bar = hsla(p.accent);
        t.drop_target = hsla(p.accent).opacity(0.2);
        t.list_hover = hsla(p.background.mix(p.selection, 0.55));
        t.list_active = hsla(p.selection);
        t.button = hsla(p.raised);
        t.button_foreground = hsla(p.text);
        t.button_hover = hsla(p.raised.mix(p.text, 0.08));
        t.secondary = hsla(p.raised);
        t.secondary_foreground = hsla(p.text);
        t.secondary_hover = hsla(p.selection);
        t.secondary_active = hsla(p.selection);
        t.primary = hsla(p.accent);
        t.primary_foreground = hsla(p.accent.readable_text());
        t.button_primary = t.primary;
        t.button_primary_foreground = t.primary_foreground;
        t.danger = hsla(p.red);
        t.danger_foreground = hsla(p.red.readable_text());
        t.button_danger = t.danger;
        t.button_danger_foreground = t.danger_foreground;
        t.scrollbar = transparent_black();
        t.scrollbar_thumb = hsla(p.text_dim).opacity(0.35);
        t.overlay = black().opacity(if dark { 0.55 } else { 0.3 });
    });
}

actions!(demo, [Slow, Refuse, Cut]);

struct Demo {
    server: TestServer,
    slow: Arc<AtomicBool>,
    sftp: Sftp,
    panel: Entity<FilesPanel>,
    computer: Option<Entity<FilesPanel>>,
    editor: Option<(Entity<RemoteEditor>, Subscription)>,
    terminal: Vec<SharedString>,
    width: f32,
    _subscription: Subscription,
}

impl Demo {
    fn panel_event(&mut self, event: &FilesEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            FilesEvent::Open { path } => {
                // One file at a time: unsaved work is asked about first.
                if let Some((editor, _)) = &self.editor
                    && editor.read(cx).is_dirty()
                {
                    editor.update(cx, |editor, cx| editor.request_close(window, cx));
                    return;
                }
                let editor = cx.new(|cx| {
                    RemoteEditor::new(self.sftp.clone(), path.clone(), "web", true, window, cx)
                });
                let subscription =
                    cx.subscribe_in(&editor, window, |this, _, event, window, cx| match event {
                        EditorEvent::Close => {
                            this.editor = None;
                            cx.notify();
                        }
                        EditorEvent::Download { path } => {
                            let path = path.clone();
                            this.panel
                                .update(cx, |panel, cx| panel.download_file(path, window, cx));
                        }
                        _ => {}
                    });
                self.editor = Some((editor, subscription));
            }
            FilesEvent::OpenInTerminal { directory } => {
                self.terminal.push(cd_command(directory).into());
            }
            FilesEvent::ChooseEditor => {
                let other = ExternalEditor::at(std::path::Path::new("notepad++.exe"));
                self.panel
                    .update(cx, |panel, cx| panel.set_external_editor(Some(other), cx));
            }
            FilesEvent::Written { path } => println!("записан {path}"),
            FilesEvent::Follow { path } => println!("следить за {path}"),
            FilesEvent::ShowComputer
            | FilesEvent::Reconnect
            | FilesEvent::Sorted(_)
            | FilesEvent::Favorite { .. } => {}
        }
        cx.notify();
    }

    /// Two transfers at once, slow enough to look at.
    fn start_transfers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.slow.store(true, Ordering::Relaxed);
        let local = std::env::temp_dir().join("boxfish-demo");
        std::fs::create_dir_all(&local).unwrap();
        let upload = local.join("release-2027-01-archive.tar.gz");
        std::fs::write(&upload, vec![1; 24 * 1024 * 1024]).unwrap();
        self.panel.update(cx, |panel, cx| {
            panel.download_to(
                format!("{ROOT}/db/backup.sql.gz"),
                local.join("backup.sql.gz"),
                cx,
            );
            panel.upload_paths(vec![upload], format!("{ROOT}/uploads"), window, cx);
        });
    }
}

impl Render for Demo {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main = match &self.editor {
            Some((editor, _)) => editor.clone().into_any_element(),
            None => v_flex()
                .size_full()
                .p_4()
                .gap_1()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(13.))
                .text_color(cx.theme().muted_foreground)
                .child("deploy@web:~$")
                .children(self.terminal.iter().cloned())
                .into_any_element(),
        };
        h_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .key_context("Demo")
            .on_action(cx.listener(|this, _: &Slow, window, cx| this.start_transfers(window, cx)))
            .on_action(cx.listener(|this, _: &Refuse, _, _| {
                this.server.state.deny_create.store(true, Ordering::SeqCst);
            }))
            .on_action(cx.listener(|this, _: &Cut, _, cx| {
                this.server.state.kill_connections();
                this.panel.update(cx, |panel, cx| panel.refresh(cx));
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h(window.viewport_size().height)
                    .child(main),
            )
            .children(self.computer.clone().map(|computer| {
                div()
                    .flex_none()
                    .w(px(self.width))
                    .h_full()
                    .border_l_1()
                    .border_color(cx.theme().border)
                    .child(computer)
            }))
            .child(
                div()
                    .flex_none()
                    .w(px(self.width))
                    .h_full()
                    .border_l_1()
                    .border_color(cx.theme().border)
                    .child(self.panel.clone()),
            )
    }
}

fn main() {
    let server = TestServer::start(ServerOptions::default());
    fill(&server);
    let dir = std::env::temp_dir().join(format!("boxfish-files-demo-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("ssh")).unwrap();
    let slow = Arc::new(AtomicBool::new(false));
    let port = throttle(server.port, slow.clone());
    let sftp = connect(&server, port, &dir);
    let _ = std::fs::remove_dir_all(&dir);
    let versions = Versions::new(&dir, "demo", true);

    let variable = |name: &str| std::env::var(name).ok();
    let theme = variable("BOXFISH_DEMO_THEME").unwrap_or_else(|| "dracula".into());
    let width = variable("BOXFISH_DEMO_WIDTH")
        .and_then(|w| w.parse().ok())
        .unwrap_or(310.);
    let offscreen = variable("BOXFISH_DEMO_OFFSCREEN").is_some();

    gpui_kit::application()
        .with_assets(boxfish_files::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            boxfish_files::init(cx);
            cx.bind_keys([
                KeyBinding::new("ctrl-alt-t", Slow, None),
                KeyBinding::new("ctrl-alt-e", Refuse, None),
                KeyBinding::new("ctrl-alt-d", Cut, None),
                KeyBinding::new("ctrl-alt-o", OpenInEditor, None),
                KeyBinding::new("ctrl-alt-v", ShowVersions, None),
                KeyBinding::new("ctrl-alt-r", Permissions, None),
                KeyBinding::new("ctrl-alt-p", ChooseEditor, None),
            ]);
            let themes = built_in();
            let id = match theme.as_str() {
                "light" => boxfish_core::theme::DEFAULT_LIGHT_THEME,
                other => other,
            };
            let palette = themes.iter().find(|t| t.id == id).unwrap_or(&themes[0]);
            apply(&palette.colors, cx);
            let size = size(px(960.), px(620.));
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size, cx)),
                focus: !offscreen,
                show: !offscreen,
                titlebar: Some(TitlebarOptions {
                    title: Some("Boxfish files demo".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let open = gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| {
                    let panel = cx.new(|cx| {
                        let mut panel = FilesPanel::new(sftp.clone(), "web", true, window, cx);
                        panel.set_root(ROOT.into(), cx);
                        panel.set_versions(Some(versions.clone()));
                        // Plays an external editor: adds a line and saves.
                        let editor = ExternalEditor::at(std::path::Path::new("Zed.exe"));
                        panel.set_external_editor(Some(editor), cx);
                        panel.set_launcher(std::rc::Rc::new(|_, file| {
                            let file = file.to_path_buf();
                            std::thread::spawn(move || {
                                std::thread::sleep(Duration::from_secs(1));
                                let mut text = std::fs::read(&file).unwrap();
                                text.extend_from_slice(b"# edited\n");
                                std::fs::write(file, text).unwrap();
                            });
                            Ok(())
                        }));
                        panel
                    });
                    let subscription =
                        cx.subscribe_in(&panel, window, |this: &mut Demo, _, event, window, cx| {
                            this.panel_event(event, window, cx)
                        });
                    window.focus(&panel.focus_handle(cx), cx);
                    let computer = std::env::var_os("BOXFISH_DEMO_COMPUTER").map(|folder| {
                        let folder = std::path::PathBuf::from(folder);
                        let computer =
                            panel.update(cx, |p, cx| cx.new(|cx| p.computer(&folder, cx)));
                        panel.update(cx, |p, cx| p.pair(Some(&computer), cx));
                        computer.update(cx, |p, cx| p.pair(Some(&panel), cx));
                        computer
                    });
                    Demo {
                        computer,
                        server,
                        slow,
                        sftp,
                        panel,
                        editor: None,
                        terminal: Vec::new(),
                        width,
                        _subscription: subscription,
                    }
                })
            });
            open.detach_and_log_err(cx);
        });
}
