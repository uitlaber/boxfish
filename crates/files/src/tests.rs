//! UI tests: the panel and the editor in a headless window, talking to the
//! core's test SSH server on 127.0.0.1.

#[path = "../../core/tests/common/mod.rs"]
mod server;

use crate::{
    EditorEvent, EditorStatus, ExternalEditor, FilesEvent, FilesPanel, OpenInEditor,
    OpenInTerminal, RemoteEditor, TransferState,
};
use boxfish_core::model::{AuthMethod, Host};
use boxfish_core::ssh::{
    self, ConnectEvent, ConnectOptions, FileEntry, FileKind, Sftp, known_hosts,
};
use boxfish_core::store::{FilesSort, SortBy};
use boxfish_core::versions::Versions;
use gpui_kit::{
    AppContext as _, Context, Entity, Modifiers, SharedString, TestAppContext, VisualTestContext,
    Window, WindowHandle, base::Root, px, size, test::TestWindowExt as _,
};
use server::{ServerOptions, TestServer, USER};
use std::cell::RefCell;
use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const ROOT: &str = "/srv";

struct Remote {
    server: TestServer,
    sftp: Sftp,
    dir: tempfile::TempDir,
}

fn remote() -> Remote {
    remote_through(ServerOptions::default(), None)
}

/// Passes bytes on slowly while `slow` is set, so a transfer can be caught
/// halfway.
fn throttle(target: u16, slow: Arc<AtomicBool>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let pump = |mut from: TcpStream, mut to: TcpStream, slow: Arc<AtomicBool>| {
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

fn remote_through(options: ServerOptions, slow: Option<Arc<AtomicBool>>) -> Remote {
    let server = TestServer::start(options);
    {
        let mut fs = server.state.fs.lock().unwrap();
        fs.add_dir(ROOT);
        fs.add_dir("/srv/web");
        fs.add_dir("/srv/web/css");
        fs.add_file("/srv/web/css/site.css", b"a{}\n");
        fs.add_file("/srv/web/index.html", b"<p>\n");
        fs.add_file("/srv/notes.txt", b"one\r\ntwo\r\n");
        fs.add_file("/srv/bom.txt", b"\xef\xbb\xbfa\r\n\tb");
        fs.add_file("/srv/data.bin", &[0, 1, 2, 3]);
        fs.add_file("/srv/.env", b"A=1\n");
    }
    let dir = tempfile::tempdir().unwrap();
    let port = match slow {
        Some(slow) => throttle(server.port, slow),
        None => server.port,
    };
    let sftp = connect(&server, port, dir.path());
    Remote { server, sftp, dir }
}

/// A new connection to the server, as after "Reconnect".
fn connect(server: &TestServer, port: u16, dir: &Path) -> Sftp {
    let known = dir.join(format!("known_hosts_{port}"));
    let key = server.state.options.host_keys[0].public_key();
    known_hosts::learn(&known, "127.0.0.1", port, key).unwrap();
    let mut host = Host::new("test", "127.0.0.1");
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

impl Remote {
    fn file(&self, path: &str) -> Option<Vec<u8>> {
        self.server
            .state
            .fs
            .lock()
            .unwrap()
            .file(path)
            .map(<[u8]>::to_vec)
    }

    fn exists(&self, path: &str) -> bool {
        self.server.state.fs.lock().unwrap().exists(path)
    }

    fn put(&self, path: &str, data: &[u8]) {
        self.server.state.fs.lock().unwrap().add_file(path, data);
    }

    fn local(&self, name: &str, data: &[u8]) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::write(&path, data).unwrap();
        path
    }
}

pub(crate) fn init(cx: &mut TestAppContext) {
    // Answers arrive from the SSH runtime's own threads.
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::init(cx);
    });
}

/// Runs the application until `done`, or fails after a few seconds.
#[track_caller]
pub(crate) fn wait(
    cx: &mut TestAppContext,
    what: &str,
    mut done: impl FnMut(&mut TestAppContext) -> bool,
) {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
        cx.executor().advance_clock(Duration::from_millis(50));
    }
}

pub(crate) fn in_window<R>(
    cx: &mut TestAppContext,
    window: WindowHandle<Root>,
    run: impl FnOnce(&mut Window, &mut gpui_kit::App) -> R,
) -> R {
    cx.update_window(window.into(), |_, window, cx| run(window, cx))
        .unwrap()
}

/// Draws a frame and clicks.
pub(crate) fn click(
    cx: &mut TestAppContext,
    window: WindowHandle<Root>,
    id: impl Into<SharedString>,
) {
    let id = id.into();
    in_window(cx, window, |window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    });
    cx.run_until_parked();
}

/// The keys on macOS and on the other systems.
const fn keys(mac: &'static str, other: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        mac
    } else {
        other
    }
}

pub(crate) fn press(cx: &mut TestAppContext, window: WindowHandle<Root>, keys: &str) {
    in_window(cx, window, |window, cx| {
        window.render_frame(cx);
        window.press(keys, cx);
    });
    cx.run_until_parked();
}

pub(crate) fn type_text(cx: &mut TestAppContext, window: WindowHandle<Root>, text: &str) {
    in_window(cx, window, |window, cx| {
        window.render_frame(cx);
        window.input(text, cx);
    });
    cx.run_until_parked();
}

pub(crate) fn shown(
    cx: &mut TestAppContext,
    window: WindowHandle<Root>,
    id: impl Into<SharedString>,
) -> bool {
    let id = id.into();
    in_window(cx, window, |window, cx| {
        window.render_frame(cx);
        window.try_find(id).is_some()
    })
}

/// Answers the question on screen and waits until it has gone.
pub(crate) fn answer(cx: &mut TestAppContext, window: WindowHandle<Root>, button: &'static str) {
    click(cx, window, button);
    wait(cx, "the question to close", |cx| !shown(cx, window, button));
}

pub(crate) struct Panel {
    pub(crate) window: WindowHandle<Root>,
    pub(crate) panel: Entity<FilesPanel>,
    pub(crate) events: Rc<RefCell<Vec<FilesEvent>>>,
}

fn open_panel(cx: &mut TestAppContext, remote: &Remote, production: bool) -> Panel {
    open_panel_on(cx, remote.sftp.clone(), ROOT, production)
}

pub(crate) fn open_panel_on(
    cx: &mut TestAppContext,
    sftp: Sftp,
    root: &str,
    production: bool,
) -> Panel {
    init(cx);
    let root = root.to_string();
    let events = Rc::new(RefCell::new(Vec::new()));
    let mut panel = None;
    let window = cx.open_window(
        size(px(320.), px(640.)),
        |window, cx: &mut Context<Root>| {
            let view = cx.new(|cx| {
                let mut panel = FilesPanel::new(sftp, "web-1", production, window, cx);
                panel.set_root(root, cx);
                panel
            });
            panel = Some(view.clone());
            Root::new(view, window, cx)
        },
    );
    let panel = panel.unwrap();
    let seen = events.clone();
    cx.update(|cx| {
        cx.subscribe(&panel, move |_, event: &FilesEvent, _| {
            seen.borrow_mut().push(event.clone())
        })
        .detach()
    });
    let opened = Panel {
        window,
        panel,
        events,
    };
    wait(cx, "the listing", |cx| !opened.names(cx).is_empty());
    opened
}

impl Panel {
    pub(crate) fn names(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.panel.read_with(cx, |panel, _| panel.visible_names())
    }

    pub(crate) fn selected(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.panel.read_with(cx, |panel, _| panel.selected_paths())
    }

    pub(crate) fn states(&self, cx: &mut TestAppContext) -> Vec<TransferState> {
        self.panel.read_with(cx, |panel, _| {
            panel.transfers().into_iter().map(|t| t.state).collect()
        })
    }

    pub(crate) fn row(&self, cx: &mut TestAppContext, path: &str) {
        click(cx, self.window, format!("row:{path}"));
    }

    pub(crate) fn download(&self, cx: &mut TestAppContext, folder: PathBuf) {
        in_window(cx, self.window, |window, cx| {
            self.panel
                .update(cx, |p, cx| p.save_selection_into(folder, window, cx))
        });
    }

    pub(crate) fn upload(&self, cx: &mut TestAppContext, local: PathBuf, target: &str) {
        let target = target.to_string();
        in_window(cx, self.window, |window, cx| {
            self.panel.update(cx, |panel, cx| {
                panel.upload_paths(vec![local], target, window, cx)
            })
        });
    }
}

#[gpui_kit::test]
fn tree_expands_hides_and_follows_the_keyboard(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    assert_eq!(
        panel.names(cx),
        ["web", "bom.txt", "data.bin", "notes.txt"],
        "folders first, hidden files left out"
    );
    click(cx, panel.window, "files-hidden");
    assert!(panel.names(cx).contains(&".env".to_string()));
    click(cx, panel.window, "files-hidden");

    panel.row(cx, "/srv/web");
    wait(cx, "the folder", |cx| {
        panel.names(cx).contains(&"index.html".to_string())
    });
    press(cx, panel.window, "down");
    assert_eq!(panel.selected(cx), ["/srv/web/css"]);
    press(cx, panel.window, "right");
    wait(cx, "the inner folder", |cx| {
        panel.names(cx).contains(&"site.css".to_string())
    });
    press(cx, panel.window, "left");
    press(cx, panel.window, "left");
    assert_eq!(panel.selected(cx), ["/srv/web"]);
    press(cx, panel.window, "shift-down");
    press(cx, panel.window, "shift-down");
    assert_eq!(
        panel.selected(cx),
        ["/srv/web", "/srv/web/css", "/srv/web/index.html"]
    );

    // Typing letters jumps to the name.
    press(cx, panel.window, "n");
    assert_eq!(panel.selected(cx), ["/srv/notes.txt"]);
    press(cx, panel.window, "enter");
    assert!(panel.events.borrow().contains(&FilesEvent::Open {
        path: "/srv/notes.txt".into()
    }));
    in_window(cx, panel.window, |window, cx| {
        window.dispatch_action(Box::new(OpenInTerminal), cx)
    });
    cx.run_until_parked();
    assert!(panel.events.borrow().contains(&FilesEvent::OpenInTerminal {
        directory: ROOT.into()
    }));
    let follow = |cx: &mut TestAppContext| {
        in_window(cx, panel.window, |window, cx| {
            window.dispatch_action(Box::new(crate::FollowLog), cx)
        });
        cx.run_until_parked();
        let followed = |event: &&FilesEvent| matches!(event, FilesEvent::Follow { .. });
        panel.events.borrow().iter().filter(followed).count()
    };
    assert_eq!(follow(cx), 1);
    assert!(panel.events.borrow().contains(&FilesEvent::Follow {
        path: "/srv/notes.txt".into()
    }));
    // A folder has nothing to follow.
    panel.row(cx, "/srv/web");
    assert_eq!(follow(cx), 1);
    panel.row(cx, "/srv/notes.txt");

    click(cx, panel.window, "files-collapse");
    assert!(!panel.names(cx).contains(&"index.html".to_string()));
}

/// Clicks the empty end of the path, beside its parts.
fn press_path(cx: &mut TestAppContext, panel: &Panel) {
    in_window(cx, panel.window, |window, cx| {
        window.render_frame(cx);
        let size = window.find("files-path").bounds().size;
        let end = gpui_kit::point(size.width - px(4.), size.height / 2.);
        window.click_at("files-path", end, cx);
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn a_typed_path_becomes_the_root(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    press_path(cx, &panel);
    type_text(cx, panel.window, "/srv/web");
    press(cx, panel.window, "enter");
    wait(cx, "the new root", |cx| {
        panel.names(cx) == ["css", "index.html"]
    });
    press_path(cx, &panel);
    type_text(cx, panel.window, "/nowhere");
    press(cx, panel.window, "enter");
    wait(cx, "the error", |cx| shown(cx, panel.window, "files-error"));
    click(cx, panel.window, "files-up");
    wait(cx, "the folder above", |cx| {
        panel.names(cx).contains(&"srv".to_string())
    });
}

#[gpui_kit::test]
fn the_path_and_the_buttons_lead_to_other_folders(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let root = |cx: &mut TestAppContext| {
        panel
            .panel
            .read_with(cx, |panel, _| panel.root().to_string())
    };
    let go = |cx: &mut TestAppContext, path: &str| {
        panel
            .panel
            .update(cx, |panel, cx| panel.set_root(path.into(), cx));
    };
    go(cx, "/srv/web");
    wait(cx, "the folder", |cx| {
        panel.names(cx) == ["css", "index.html"]
    });

    // «/», «srv», «web»: the middle one opens its folder.
    click(cx, panel.window, "files-step-1");
    wait(cx, "the folder above", |cx| {
        panel.names(cx).contains(&"web".to_string())
    });
    assert_eq!(root(cx), "/srv");
    click(cx, panel.window, "files-step-0");
    wait(cx, "the top", |cx| {
        panel.names(cx).contains(&"srv".to_string())
    });
    assert_eq!(root(cx), "/");
    // Nothing is above the top.
    click(cx, panel.window, "files-parent");
    assert_eq!(root(cx), "/");

    // Back the same way, and no further.
    click(cx, panel.window, "files-back");
    assert_eq!(root(cx), "/srv");
    click(cx, panel.window, "files-back");
    wait(cx, "the first folder", |cx| {
        panel.names(cx) == ["css", "index.html"]
    });
    click(cx, panel.window, "files-back");
    assert_eq!(root(cx), "/srv/web");

    // A folder of the tree becomes the top, also with the keys.
    panel.row(cx, "/srv/web/css");
    in_window(cx, panel.window, |window, cx| {
        window.dispatch_action(Box::new(crate::EnterFolder), cx)
    });
    cx.run_until_parked();
    assert_eq!(root(cx), "/srv/web/css");
    press(cx, panel.window, "alt-up");
    assert_eq!(root(cx), "/srv/web");
    press(cx, panel.window, "alt-left");
    assert_eq!(root(cx), "/srv/web/css");
    click(cx, panel.window, "files-home");
    let home = root(cx);
    assert_ne!(home, "/srv/web/css");
    press(cx, panel.window, "alt-left");
    press(cx, panel.window, "alt-home");
    assert_eq!(root(cx), home);

    // The middle of a deep path is folded, and the line stays in the panel.
    go(
        cx,
        "/one/two/three/a-very-long-folder-name-here/another-long-name/last",
    );
    for id in [
        "files-step-0",
        "files-step-1",
        "files-step-4",
        "files-collapse",
    ] {
        let bounds = in_window(cx, panel.window, |window, cx| {
            window.render_frame(cx);
            window.find(id).bounds()
        });
        assert!(
            bounds.left() >= px(0.) && bounds.right() <= px(320.),
            "{id} {bounds:?}"
        );
    }
    click(cx, panel.window, "files-step-1");
    assert_eq!(root(cx), "/one/two/three");
}

#[gpui_kit::test]
fn ten_thousand_rows_only_draw_what_is_on_screen(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let entries = (0..10_000)
        .map(|n| FileEntry {
            name: format!("page-{n:05}.html"),
            path: format!("{ROOT}/page-{n:05}.html"),
            kind: FileKind::File,
            size: 3,
            modified: None,
            permissions: None,
            target_is_dir: false,
        })
        .collect();
    panel.panel.update(cx, |panel, cx| {
        panel.show_listing(entries, cx);
    });
    assert_eq!(panel.names(cx).len(), 10_000);
    assert!(shown(cx, panel.window, "row:/srv/page-00000.html"));
    assert!(!shown(cx, panel.window, "row:/srv/page-00100.html"));
    panel.row(cx, "/srv/page-00000.html");
    press(cx, panel.window, "end");
    assert!(shown(cx, panel.window, "row:/srv/page-09999.html"));
    assert!(!shown(cx, panel.window, "row:/srv/page-00000.html"));
}

#[gpui_kit::test]
fn renames_and_creates_in_the_row(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    panel.row(cx, "/srv/notes.txt");
    press(cx, panel.window, "f2");
    // The stem is selected, so the extension stays.
    type_text(cx, panel.window, "todo");
    press(cx, panel.window, "enter");
    wait(cx, "the rename", |cx| {
        panel.selected(cx) == ["/srv/todo.txt"]
    });
    assert!(remote.exists("/srv/todo.txt") && !remote.exists("/srv/notes.txt"));

    // Escape changes nothing.
    press(cx, panel.window, "f2");
    type_text(cx, panel.window, "other");
    press(cx, panel.window, "escape");
    assert!(remote.exists("/srv/todo.txt") && !remote.exists("/srv/other.txt"));

    // A taken name is refused, and so is a path.
    press(cx, panel.window, "f2");
    type_text(cx, panel.window, "bom");
    press(cx, panel.window, "enter");
    assert_eq!(remote.file("/srv/todo.txt").unwrap(), b"one\r\ntwo\r\n");
    assert!(matches!(
        panel.states(cx).as_slice(),
        [TransferState::Failed(_)]
    ));

    click(cx, panel.window, "files-new-folder");
    type_text(cx, panel.window, "logs");
    press(cx, panel.window, "enter");
    wait(cx, "the folder", |cx| {
        panel.names(cx).contains(&"logs".to_string())
    });
    assert!(remote.exists("/srv/logs"));
}

#[gpui_kit::test]
fn deleting_on_production_needs_the_button(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, true);
    panel.row(cx, "/srv/notes.txt");
    press(cx, panel.window, "delete");
    assert!(shown(cx, panel.window, "files-production-warning"));
    press(cx, panel.window, "enter");
    assert!(!shown(cx, panel.window, "files-production-warning"));
    assert!(
        remote.exists("/srv/notes.txt"),
        "Enter is not a confirmation"
    );

    panel.row(cx, "/srv/notes.txt");
    press(cx, panel.window, "delete");
    answer(cx, panel.window, "delete");
    wait(cx, "the deletion", |cx| {
        !panel.names(cx).contains(&"notes.txt".to_string())
    });
    assert!(!remote.exists("/srv/notes.txt"));
}

#[gpui_kit::test]
fn a_taken_name_asks_what_to_do(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let local = remote.local("notes.txt", b"new");
    let original = remote.file("/srv/notes.txt").unwrap();

    for choice in ["cancel", "skip"] {
        panel.upload(cx, local.clone(), ROOT);
        wait(cx, "the question", |cx| {
            shown(cx, panel.window, "keep-both")
        });
        answer(cx, panel.window, choice);
        assert_eq!(remote.file("/srv/notes.txt").unwrap(), original);
    }

    panel.upload(cx, local.clone(), ROOT);
    wait(cx, "the question", |cx| {
        shown(cx, panel.window, "keep-both")
    });
    answer(cx, panel.window, "keep-both");
    wait(cx, "the second copy", |_| {
        remote.file("/srv/notes (2).txt").as_deref() == Some(b"new")
    });
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), original);

    panel.upload(cx, local, ROOT);
    wait(cx, "the question", |cx| shown(cx, panel.window, "replace"));
    answer(cx, panel.window, "replace");
    wait(cx, "the replacement", |_| {
        remote.file("/srv/notes.txt").as_deref() == Some(b"new")
    });
}

#[gpui_kit::test]
fn saves_of_an_external_editor_are_sent_by_the_button(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let opened = Rc::new(RefCell::new(None::<PathBuf>));
    let seen = opened.clone();
    panel.panel.update(cx, |panel, cx| {
        let editor = ExternalEditor::at(std::path::Path::new("C:/Zed/Zed.exe"));
        panel.set_external_editor(Some(editor), cx);
        panel.set_launcher(Rc::new(move |editor, path| {
            assert_eq!(editor.name, "Zed");
            *seen.borrow_mut() = Some(path.to_path_buf());
            Ok(())
        }))
    });
    panel.row(cx, "/srv/notes.txt");
    in_window(cx, panel.window, |window, cx| {
        window.dispatch_action(Box::new(OpenInEditor), cx)
    });
    wait(cx, "the launch", |_| opened.borrow().is_some());
    let copy = opened.borrow().clone().unwrap();
    assert_eq!(std::fs::read(&copy).unwrap(), b"one\r\ntwo\r\n");

    let send = "files-code-send-1";
    std::fs::write(&copy, b"saved by the editor\n").unwrap();
    wait(cx, "the button", |cx| shown(cx, panel.window, send));
    // Nothing leaves this computer until the person says so.
    cx.executor().advance_clock(Duration::from_secs(10));
    cx.run_until_parked();
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"one\r\ntwo\r\n");
    assert!(
        panel
            .panel
            .read_with(cx, |panel, _| panel.has_unsent_changes())
    );

    // Undone in the editor: there is nothing to send any more.
    std::fs::write(&copy, b"one\r\ntwo\r\n").unwrap();
    wait(cx, "the button to go", |cx| !shown(cx, panel.window, send));

    std::fs::write(&copy, b"saved by the editor\n").unwrap();
    wait(cx, "the button again", |cx| shown(cx, panel.window, send));
    send_changes(cx, &panel, send);
    wait(cx, "the upload", |_| {
        remote.file("/srv/notes.txt").as_deref() == Some(b"saved by the editor\n")
    });
    wait(cx, "the copy to count as sent", |cx| {
        panel
            .panel
            .read_with(cx, |panel, _| !panel.has_unsent_changes())
    });

    // Somebody else changes the file: nothing is overwritten without asking.
    remote.put("/srv/notes.txt", b"theirs");
    std::fs::write(&copy, b"mine, longer than theirs").unwrap();
    wait(cx, "the button for the conflict", |cx| {
        shown(cx, panel.window, send)
    });
    send_changes(cx, &panel, send);
    wait(cx, "the conflict", |cx| {
        shown(cx, panel.window, "overwrite")
    });
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"theirs");
    answer(cx, panel.window, "cancel");
    // The panel keeps a copy it could not send; the test has no use for it.
    std::fs::remove_dir_all(copy.parent().unwrap()).unwrap();
}

/// The arrow of a changed file, then the button under what it would change.
fn send_changes(cx: &mut TestAppContext, panel: &Panel, arrow: &'static str) {
    click(cx, panel.window, arrow);
    wait(cx, "the changes", |cx| shown(cx, panel.window, "send"));
    answer(cx, panel.window, "send");
}

pub(crate) struct Editing {
    pub(crate) window: WindowHandle<Root>,
    pub(crate) editor: Entity<RemoteEditor>,
    pub(crate) events: Rc<RefCell<Vec<EditorEvent>>>,
}

fn open_editor(cx: &mut TestAppContext, remote: &Remote, path: &str) -> Editing {
    open_editor_on(cx, remote.sftp.clone(), path)
}

pub(crate) fn open_editor_on(cx: &mut TestAppContext, sftp: Sftp, path: &str) -> Editing {
    init(cx);
    let path = path.to_string();
    let mut editor = None;
    let window = cx.open_window(
        size(px(700.), px(500.)),
        |window, cx: &mut Context<Root>| {
            let view = cx.new(|cx| RemoteEditor::new(sftp, path, "web-1", true, window, cx));
            editor = Some(view.clone());
            Root::new(view, window, cx)
        },
    );
    let editor = editor.unwrap();
    let events = Rc::new(RefCell::new(Vec::new()));
    let seen = events.clone();
    cx.update(|cx| {
        cx.subscribe(&editor, move |_, event: &EditorEvent, _| {
            seen.borrow_mut().push(event.clone())
        })
        .detach()
    });
    let opened = Editing {
        window,
        editor,
        events,
    };
    wait(cx, "the file", |cx| {
        opened
            .editor
            .read_with(cx, |e, _| *e.status() != EditorStatus::Loading)
    });
    opened
}

impl Editing {
    pub(crate) fn dirty(&self, cx: &mut TestAppContext) -> bool {
        self.editor.read_with(cx, |e, _| e.is_dirty())
    }

    pub(crate) fn type_and_save(&self, cx: &mut TestAppContext, text: &str) {
        type_text(cx, self.window, text);
        assert!(self.dirty(cx));
        press(cx, self.window, keys("cmd-s", "ctrl-s"));
    }
}

#[gpui_kit::test]
fn saving_keeps_line_ends_and_the_byte_order_mark(cx: &mut TestAppContext) {
    let remote = remote();
    let editor = open_editor(cx, &remote, "/srv/bom.txt");
    assert!(!editor.dirty(cx));
    editor.type_and_save(cx, "x");
    wait(cx, "the save", |cx| !editor.dirty(cx));
    assert_eq!(
        remote.file("/srv/bom.txt").unwrap(),
        b"\xef\xbb\xbfxa\r\n\tb"
    );
}

#[gpui_kit::test]
fn a_change_on_the_server_is_not_overwritten_silently(cx: &mut TestAppContext) {
    let remote = remote();
    let editor = open_editor(cx, &remote, "/srv/notes.txt");
    remote.put("/srv/notes.txt", b"somebody else wrote this");
    editor.type_and_save(cx, "mine ");
    wait(cx, "the question", |cx| {
        shown(cx, editor.window, "overwrite")
    });
    answer(cx, editor.window, "cancel");
    assert!(editor.dirty(cx));
    assert_eq!(
        remote.file("/srv/notes.txt").unwrap(),
        b"somebody else wrote this"
    );

    press(cx, editor.window, keys("cmd-s", "ctrl-s"));
    wait(cx, "the question", |cx| {
        shown(cx, editor.window, "overwrite")
    });
    answer(cx, editor.window, "overwrite");
    wait(cx, "the save", |cx| !editor.dirty(cx));
    assert_eq!(
        remote.file("/srv/notes.txt").unwrap(),
        b"mine one\r\ntwo\r\n"
    );
}

#[gpui_kit::test]
fn writing_in_place_is_asked_first(cx: &mut TestAppContext) {
    let remote = remote();
    let editor = open_editor(cx, &remote, "/srv/notes.txt");
    remote
        .server
        .state
        .deny_create
        .store(true, Ordering::SeqCst);
    editor.type_and_save(cx, "x");
    wait(cx, "the question", |cx| {
        shown(cx, editor.window, "in-place")
    });
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"one\r\ntwo\r\n");
    answer(cx, editor.window, "in-place");
    wait(cx, "the save", |cx| !editor.dirty(cx));
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"xone\r\ntwo\r\n");
}

#[gpui_kit::test]
fn a_failed_save_keeps_the_text(cx: &mut TestAppContext) {
    let remote = remote();
    let editor = open_editor(cx, &remote, "/srv/notes.txt");
    *remote.server.state.write_budget.lock().unwrap() = Some(0);
    editor.type_and_save(cx, "keep me ");
    wait(cx, "the error", |cx| {
        editor.editor.read_with(cx, |e, _| e.error().is_some())
    });
    assert!(editor.dirty(cx));
    let text = editor.editor.read_with(cx, |e, cx| e.text(cx)).unwrap();
    assert!(text.starts_with("keep me one"));
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"one\r\ntwo\r\n");
}

#[gpui_kit::test]
fn closing_with_changes_asks_and_binary_files_are_not_opened(cx: &mut TestAppContext) {
    let remote = remote();
    let editor = open_editor(cx, &remote, "/srv/notes.txt");
    type_text(cx, editor.window, "x");
    press(cx, editor.window, keys("cmd-w", "ctrl-w"));
    assert!(shown(cx, editor.window, "discard"));
    press(cx, editor.window, "enter");
    assert!(!editor.events.borrow().contains(&EditorEvent::Close));
    press(cx, editor.window, keys("cmd-w", "ctrl-w"));
    answer(cx, editor.window, "discard");
    assert!(editor.events.borrow().contains(&EditorEvent::Close));

    let binary = open_editor(cx, &remote, "/srv/data.bin");
    assert_eq!(
        binary.editor.read_with(cx, |e, _| e.status().clone()),
        EditorStatus::NotText
    );
    click(cx, binary.window, "editor-download");
    assert!(binary.events.borrow().contains(&EditorEvent::Download {
        path: "/srv/data.bin".into()
    }));
}

/// Every file under `folder`, relative to it, with forward slashes.
fn local_files(folder: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            match path.is_dir() {
                true => stack.push(path),
                false => {
                    let relative = path.strip_prefix(folder).unwrap();
                    found.push(relative.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }
    found.sort();
    found
}

fn leftovers(remote: &Remote) -> Vec<String> {
    let paths = remote.server.state.fs.lock().unwrap().paths();
    paths
        .into_iter()
        .filter(|p| p.contains(".boxfish-"))
        .collect()
}

fn ctrl_click(cx: &mut TestAppContext, window: WindowHandle<Root>, id: &str) {
    let secondary = cx.update(|cx| Modifiers::secondary_key(cx));
    let id = SharedString::from(id.to_string());
    let center = in_window(cx, window, |window, cx| {
        window.render_frame(cx);
        window.find(id).bounds().center()
    });
    VisualTestContext::from_window(window.into(), cx).simulate_click(center, secondary);
    cx.run_until_parked();
}

#[gpui_kit::test]
fn ctrl_click_adds_and_removes_from_the_selection(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    panel.row(cx, "/srv/bom.txt");
    ctrl_click(cx, panel.window, "row:/srv/notes.txt");
    assert_eq!(panel.selected(cx), ["/srv/bom.txt", "/srv/notes.txt"]);
    ctrl_click(cx, panel.window, "row:/srv/bom.txt");
    assert_eq!(panel.selected(cx), ["/srv/notes.txt"]);
    // A Ctrl-click on a folder selects it without opening it.
    ctrl_click(cx, panel.window, "row:/srv/web");
    assert!(!panel.names(cx).contains(&"index.html".to_string()));
}

#[gpui_kit::test]
fn downloads_stay_inside_the_folder_and_lose_nothing(cx: &mut TestAppContext) {
    let remote = remote();
    {
        let mut fs = remote.server.state.fs.lock().unwrap();
        fs.add_dir("/srv/pack");
        fs.add_dir("/srv/pack/inner");
        fs.add_dir("/srv/pack/empty");
        fs.add_file("/srv/pack/a.txt", b"lower");
        fs.add_file("/srv/pack/A.txt", b"upper");
        fs.add_file("/srv/pack/..\\x", b"sly");
        fs.add_file("/srv/pack/inner/b.txt", b"deep");
    }
    let panel = open_panel(cx, &remote, false);
    let folder = remote.dir.path().join("saved");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("notes.txt"), b"mine already").unwrap();

    panel.row(cx, "/srv/pack");
    wait(cx, "the folder", |cx| {
        panel.names(cx).contains(&"a.txt".to_string())
    });
    ctrl_click(cx, panel.window, "row:/srv/notes.txt");
    panel.download(cx, folder.clone());
    wait(cx, "a name conflict", |cx| {
        shown(cx, panel.window, "keep-both")
    });
    answer(cx, panel.window, "keep-both");
    wait(cx, "the downloads", |cx| {
        let states = panel.states(cx);
        !states.is_empty() && states.iter().all(|s| *s != TransferState::Running)
    });
    assert!(panel.states(cx).iter().all(|s| *s == TransferState::Done));

    let files = local_files(&folder);
    let read = |name: &str| std::fs::read(folder.join(name)).unwrap();
    // The file that was there keeps its contents; the new one gets a number.
    assert_eq!(read("notes.txt"), b"mine already");
    assert_eq!(read("notes (2).txt"), b"one\r\ntwo\r\n");
    let mut contents: Vec<Vec<u8>> = files
        .iter()
        .filter(|f| f.starts_with("pack/"))
        .map(|f| read(f))
        .collect();
    contents.sort();
    let expected: [&[u8]; 4] = [b"deep", b"lower", b"sly", b"upper"];
    assert_eq!(contents, expected, "{files:?}");
    assert!(folder.join("pack/empty").is_dir());
    assert!(files.contains(&"pack/.._x".to_string()), "{files:?}");
    // Nothing appeared beside the chosen folder.
    assert!(!remote.dir.path().join("x").exists());
    assert!(!folder.join("x").exists());
}

/// Clicks the cross of the only transfer once some bytes have moved.
fn cancel_halfway(cx: &mut TestAppContext, panel: &Panel, slow: &AtomicBool) {
    wait(cx, "the middle of the transfer", |cx| {
        panel.panel.read_with(cx, |p, _| {
            p.transfers().iter().any(|t| t.done > 0 && t.done < t.total)
        })
    });
    click(cx, panel.window, "files-job-x-1");
    wait(cx, "the cancellation", |cx| {
        panel.states(cx) == [TransferState::Cancelled]
    });
    slow.store(false, Ordering::Relaxed);
}

#[gpui_kit::test]
fn a_cancelled_upload_keeps_the_old_file(cx: &mut TestAppContext) {
    let slow = Arc::new(AtomicBool::new(false));
    let remote = remote_through(ServerOptions::default(), Some(slow.clone()));
    let panel = open_panel(cx, &remote, false);
    let local = remote.local("notes.txt", &vec![b'n'; 4 * 1024 * 1024]);
    let original = remote.file("/srv/notes.txt").unwrap();
    slow.store(true, Ordering::Relaxed);
    panel.upload(cx, local.clone(), ROOT);
    wait(cx, "the question", |cx| shown(cx, panel.window, "replace"));
    answer(cx, panel.window, "replace");
    cancel_halfway(cx, &panel, &slow);
    wait(cx, "the temporary file to go", |_| {
        leftovers(&remote).is_empty()
    });
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), original);
}

#[gpui_kit::test]
fn a_cancelled_upload_of_a_new_file_leaves_no_name(cx: &mut TestAppContext) {
    let slow = Arc::new(AtomicBool::new(false));
    let remote = remote_through(ServerOptions::default(), Some(slow.clone()));
    let panel = open_panel(cx, &remote, false);
    let local = remote.local("big.bin", &vec![b'n'; 4 * 1024 * 1024]);
    slow.store(true, Ordering::Relaxed);
    panel.upload(cx, local, ROOT);
    cancel_halfway(cx, &panel, &slow);
    wait(cx, "the temporary file to go", |_| {
        leftovers(&remote).is_empty()
    });
    assert!(!remote.exists("/srv/big.bin"));
}

#[gpui_kit::test]
fn a_cancelled_download_keeps_the_old_file(cx: &mut TestAppContext) {
    let slow = Arc::new(AtomicBool::new(false));
    let remote = remote_through(ServerOptions::default(), Some(slow.clone()));
    remote.put("/srv/big.bin", &vec![7; 4 * 1024 * 1024]);
    let panel = open_panel(cx, &remote, false);
    let folder = remote.dir.path().join("saved");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("old.bin"), b"old").unwrap();
    for (number, name) in ["old.bin", "new.bin"].into_iter().enumerate() {
        slow.store(true, Ordering::Relaxed);
        panel.panel.update(cx, |p, cx| {
            p.download_to("/srv/big.bin".into(), folder.join(name), cx)
        });
        wait(cx, "the middle of the download", |cx| {
            panel.panel.read_with(cx, |p, _| {
                p.transfers().iter().any(|t| t.done > 0 && t.done < t.total)
            })
        });
        click(cx, panel.window, format!("files-job-x-{}", number + 1));
        wait(cx, "the cancellation", |cx| {
            panel.states(cx).last() == Some(&TransferState::Cancelled)
        });
        slow.store(false, Ordering::Relaxed);
    }
    wait(cx, "the partial files to go", |_| {
        local_files(&folder) == ["old.bin"]
    });
    assert_eq!(std::fs::read(folder.join("old.bin")).unwrap(), b"old");
}

#[gpui_kit::test]
fn uploads_a_folder_with_everything_in_it(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let site = remote.dir.path().join("site");
    std::fs::create_dir_all(site.join("a/b")).unwrap();
    std::fs::create_dir_all(site.join("empty")).unwrap();
    std::fs::write(site.join("top.txt"), b"top").unwrap();
    std::fs::write(site.join("a/b/deep.txt"), b"deep").unwrap();
    panel.upload(cx, site, ROOT);
    wait(cx, "the upload", |cx| {
        panel.states(cx) == [TransferState::Done]
    });
    assert_eq!(remote.file("/srv/site/top.txt").unwrap(), b"top");
    assert_eq!(remote.file("/srv/site/a/b/deep.txt").unwrap(), b"deep");
    assert!(remote.exists("/srv/site/empty"));
    assert!(leftovers(&remote).is_empty());
}

#[gpui_kit::test]
fn deleting_a_folder_never_follows_links(cx: &mut TestAppContext) {
    // Some servers list a link as whatever it points to.
    for follows in [false, true] {
        let options = ServerOptions {
            listing_follows_links: follows,
            ..ServerOptions::default()
        };
        let remote = remote_through(options, None);
        {
            let mut fs = remote.server.state.fs.lock().unwrap();
            fs.add_dir("/srv/keep");
            fs.add_file("/srv/keep/precious", b"stay");
            fs.add_dir("/srv/del");
            fs.add_dir("/srv/del/sub");
            fs.add_file("/srv/del/sub/f", b"go");
            fs.add_link("/srv/del/inside", "/srv/del/sub");
            fs.add_link("/srv/del/outside", "/srv/keep");
            fs.add_link("/srv/del/outfile", "/srv/keep/precious");
            fs.add_link("/srv/shortcut", "/srv/keep");
        }
        let panel = open_panel(cx, &remote, false);
        panel.row(cx, "/srv/shortcut");
        ctrl_click(cx, panel.window, "row:/srv/shortcut");
        ctrl_click(cx, panel.window, "row:/srv/shortcut");
        ctrl_click(cx, panel.window, "row:/srv/del");
        press(cx, panel.window, "delete");
        answer(cx, panel.window, "delete");
        wait(cx, "the deletion", |cx| {
            panel.states(cx) == [TransferState::Done]
        });
        assert!(!remote.exists("/srv/del"), "follows={follows}");
        assert!(!remote.exists("/srv/shortcut"), "follows={follows}");
        assert_eq!(remote.file("/srv/keep/precious").unwrap(), b"stay");
    }
}

#[gpui_kit::test]
fn a_refused_delete_stops_and_shows_what_is_left(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    panel.row(cx, "/srv/bom.txt");
    ctrl_click(cx, panel.window, "row:/srv/data.bin");
    ctrl_click(cx, panel.window, "row:/srv/notes.txt");
    press(cx, panel.window, "delete");
    // The second one disappears behind the panel's back, so removing it fails.
    remote
        .server
        .state
        .fs
        .lock()
        .unwrap()
        .nodes
        .remove("/srv/data.bin");
    answer(cx, panel.window, "delete");
    wait(cx, "the failure", |cx| {
        matches!(panel.states(cx).as_slice(), [TransferState::Failed(_)])
    });
    assert!(!remote.exists("/srv/bom.txt"));
    assert!(remote.exists("/srv/notes.txt"), "nothing after the failure");
    wait(cx, "the fresh listing", |cx| {
        panel.names(cx) == ["web", "notes.txt"]
    });
}

#[gpui_kit::test]
fn unsaved_text_survives_a_reconnect(cx: &mut TestAppContext) {
    let remote = remote();
    let editor = open_editor(cx, &remote, "/srv/notes.txt");
    type_text(cx, editor.window, "kept ");
    remote.server.state.kill_connections();
    press(cx, editor.window, keys("cmd-s", "ctrl-s"));
    wait(cx, "the error", |cx| {
        editor.editor.read_with(cx, |e, _| e.error().is_some())
    });
    assert!(editor.dirty(cx));

    let fresh = connect(&remote.server, remote.server.port, remote.dir.path());
    in_window(cx, editor.window, |window, cx| {
        editor
            .editor
            .update(cx, |e, cx| e.set_sftp(fresh, window, cx))
    });
    assert!(editor.dirty(cx));
    press(cx, editor.window, keys("cmd-s", "ctrl-s"));
    wait(cx, "the save", |cx| !editor.dirty(cx));
    assert_eq!(
        remote.file("/srv/notes.txt").unwrap(),
        b"kept one\r\ntwo\r\n"
    );
}

fn versions_in(cx: &mut TestAppContext, panel: &Panel, dir: &Path, on: bool) {
    let versions = Versions::new(dir, "me@web-1:22", on);
    panel
        .panel
        .update(cx, |panel, _| panel.set_versions(Some(versions)));
}

fn open_versions(cx: &mut TestAppContext, panel: &Panel, path: &str) {
    panel.row(cx, path);
    in_window(cx, panel.window, |window, cx| {
        window.dispatch_action(Box::new(crate::ShowVersions), cx)
    });
}

#[gpui_kit::test]
fn a_changed_file_gets_its_old_bytes_back(cx: &mut TestAppContext) {
    let remote = remote();
    // Windows-1251 and a lone zero: not text in UTF-8 at all.
    let original = b"\xcf\xf0\xe8\xe2\xe5\xf2\r\n\0\xff";
    remote.put("/srv/notes.txt", original);
    let data = tempfile::tempdir().unwrap();
    let panel = open_panel(cx, &remote, true);
    versions_in(cx, &panel, data.path(), true);
    let opened = Rc::new(RefCell::new(None::<PathBuf>));
    let seen = opened.clone();
    panel.panel.update(cx, |panel, cx| {
        let editor = ExternalEditor::at(Path::new("C:/Zed/Zed.exe"));
        panel.set_external_editor(Some(editor), cx);
        panel.set_launcher(Rc::new(move |_, path| {
            *seen.borrow_mut() = Some(path.to_path_buf());
            Ok(())
        }))
    });

    open_versions(cx, &panel, "/srv/notes.txt");
    wait(cx, "the empty list", |cx| shown(cx, panel.window, "close"));
    assert!(!shown(cx, panel.window, "version-0"));
    answer(cx, panel.window, "close");

    in_window(cx, panel.window, |window, cx| {
        window.dispatch_action(Box::new(OpenInEditor), cx)
    });
    wait(cx, "the launch", |_| opened.borrow().is_some());
    let copy = opened.borrow().clone().unwrap();
    std::fs::write(&copy, b"broken").unwrap();
    wait(cx, "the button", |cx| {
        shown(cx, panel.window, "files-code-send-1")
    });
    send_changes(cx, &panel, "files-code-send-1");
    // The line of the sent file leads to the versions too.
    let versions = "files-code-versions-1";
    wait(cx, "the upload", |cx| shown(cx, panel.window, versions));
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"broken");

    click(cx, panel.window, versions);
    wait(cx, "the list", |cx| shown(cx, panel.window, "version-0"));
    assert!(!shown(cx, panel.window, "version-1"));
    click(cx, panel.window, "version-0");
    wait(cx, "the question", |cx| shown(cx, panel.window, "restore"));
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"broken");
    answer(cx, panel.window, "restore");
    wait(cx, "the old file", |_| {
        remote.file("/srv/notes.txt").as_deref() == Some(original)
    });
    wait(cx, "the event", |_| {
        panel.events.borrow().contains(&FilesEvent::Written {
            path: "/srv/notes.txt".into(),
        })
    });
    open_versions(cx, &panel, "/srv/notes.txt");
    wait(cx, "two versions", |cx| {
        shown(cx, panel.window, "version-1")
    });
    answer(cx, panel.window, "close");

    // The external editor still shows what was sent: saving that again must
    // not undo the return in silence.
    std::fs::write(&copy, b"broken again").unwrap();
    wait(cx, "the button", |cx| {
        shown(cx, panel.window, "files-code-send-1")
    });
    send_changes(cx, &panel, "files-code-send-1");
    wait(cx, "the conflict", |cx| {
        shown(cx, panel.window, "overwrite")
    });
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), original);
    answer(cx, panel.window, "cancel");
    std::fs::remove_dir_all(copy.parent().unwrap()).unwrap();
}

/// The text of the version on screen, selected and copied by hand.
fn select_all_of_version(cx: &mut TestAppContext, panel: &Panel) -> String {
    click(cx, panel.window, "version-whole");
    click(cx, panel.window, "version-text");
    press(cx, panel.window, keys("cmd-a", "ctrl-a"));
    press(cx, panel.window, keys("cmd-c", "ctrl-c"));
    cx.read_from_clipboard().and_then(|c| c.text()).unwrap()
}

fn view_latest(cx: &mut TestAppContext, panel: &Panel, path: &str) {
    open_versions(cx, panel, path);
    wait(cx, "the list", |cx| shown(cx, panel.window, "view-0"));
    click(cx, panel.window, "view-0");
    wait(cx, "the version", |cx| shown(cx, panel.window, "copy"));
    wait(cx, "the list to go", |cx| {
        !shown(cx, panel.window, "view-0")
    });
}

#[gpui_kit::test]
fn a_version_is_looked_at_without_touching_the_file(cx: &mut TestAppContext) {
    let remote = remote();
    let data = tempfile::tempdir().unwrap();
    let versions = Versions::new(data.path(), "me@web-1:22", true);
    let old = "\u{feff}первая\r\n\tвторая\r\n";
    versions.keep("/srv/notes.txt", old.as_bytes(), 1).unwrap();
    let panel = open_panel(cx, &remote, true);
    versions_in(cx, &panel, data.path(), true);

    view_latest(cx, &panel, "/srv/notes.txt");
    wait(cx, "the changes", |cx| shown(cx, panel.window, "diff"));
    click(cx, panel.window, "copy");
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some(old)
    );
    assert!(shown(cx, panel.window, "version-copied"));
    assert_eq!(select_all_of_version(cx, &panel), "первая\n\tвторая\n");
    // The line numbers take the window's colors, also when the theme changes.
    let matched = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let theme = gpui_kit::component::Theme::global(cx);
            let style = &theme.highlight_theme.style;
            style.editor_gutter_background == Some(theme.background)
        })
    };
    assert!(matched(cx));
    cx.update(|cx| {
        gpui_kit::component::Theme::update(cx, |theme| {
            theme.colors.background = gpui_kit::red();
        })
    });
    cx.run_until_parked();
    assert!(matched(cx));
    // Typing into it changes nothing.
    type_text(cx, panel.window, "typed");
    assert_eq!(select_all_of_version(cx, &panel), "первая\n\tвторая\n");
    click(cx, panel.window, "version-changes");
    assert!(shown(cx, panel.window, "diff"));

    // Back to the list, and from the view to the usual question.
    click(cx, panel.window, "back");
    wait(cx, "the list", |cx| shown(cx, panel.window, "view-0"));
    wait(cx, "the view to go", |cx| !shown(cx, panel.window, "copy"));
    click(cx, panel.window, "view-0");
    wait(cx, "the version", |cx| {
        shown(cx, panel.window, "version-restore")
    });
    wait(cx, "the list to go", |cx| {
        !shown(cx, panel.window, "view-0")
    });
    click(cx, panel.window, "version-restore");
    wait(cx, "the question", |cx| shown(cx, panel.window, "restore"));
    answer(cx, panel.window, "cancel");
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"one\r\ntwo\r\n");
    assert_eq!(versions.list("/srv/notes.txt").len(), 1);
    assert!(leftovers(&remote).is_empty());
}

#[gpui_kit::test]
fn a_version_can_be_read_without_the_current_file(cx: &mut TestAppContext) {
    let remote = remote();
    let data = tempfile::tempdir().unwrap();
    let versions = Versions::new(data.path(), "me@web-1:22", true);
    versions.keep("/srv/notes.txt", b"kept\n", 1).unwrap();
    versions.keep("/srv/data.bin", &[0, 9], 1).unwrap();
    versions
        .keep("/srv/bom.txt", b"\xef\xbb\xbfa\r\n\tb", 1)
        .unwrap();
    let panel = open_panel(cx, &remote, false);
    versions_in(cx, &panel, data.path(), true);

    view_latest(cx, &panel, "/srv/bom.txt");
    wait(cx, "no differences", |cx| {
        shown(cx, panel.window, "version-same")
    });
    answer(cx, panel.window, "close");

    open_versions(cx, &panel, "/srv/notes.txt");
    wait(cx, "the list", |cx| shown(cx, panel.window, "view-0"));
    // Gone after the list was opened.
    remote
        .server
        .state
        .fs
        .lock()
        .unwrap()
        .nodes
        .remove("/srv/notes.txt");
    click(cx, panel.window, "view-0");
    wait(cx, "the reason", |cx| {
        shown(cx, panel.window, "version-unknown")
    });
    wait(cx, "the list to go", |cx| {
        !shown(cx, panel.window, "view-0")
    });
    assert_eq!(select_all_of_version(cx, &panel), "kept\n");
    assert!(!remote.exists("/srv/notes.txt"));
    answer(cx, panel.window, "close");

    view_latest(cx, &panel, "/srv/data.bin");
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("mine".into()));
    click(cx, panel.window, "copy");
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some("mine")
    );
    click(cx, panel.window, "version-whole");
    assert!(!shown(cx, panel.window, "version-text"));
    assert_eq!(remote.file("/srv/data.bin").unwrap(), [0, 1, 2, 3]);
}

#[gpui_kit::test]
fn the_built_in_editor_keeps_what_it_replaces(cx: &mut TestAppContext) {
    let remote = remote();
    let data = tempfile::tempdir().unwrap();
    let versions = |on| Versions::new(data.path(), "me@web-1:22", on);
    let editor = open_editor(cx, &remote, "/srv/notes.txt");
    let set = |cx: &mut TestAppContext, versions| {
        editor
            .editor
            .update(cx, |editor, _| editor.set_versions(Some(versions)))
    };
    set(cx, versions(true));
    editor.type_and_save(cx, "x");
    wait(cx, "the save", |cx| !editor.dirty(cx));
    let kept = versions(true).list("/srv/notes.txt");
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].read().unwrap(), b"one\r\ntwo\r\n");

    // Somebody else's text is what gets replaced here, so it is kept.
    remote.put("/srv/notes.txt", b"somebody else wrote this");
    editor.type_and_save(cx, "y");
    wait(cx, "the question", |cx| {
        shown(cx, editor.window, "overwrite")
    });
    assert_eq!(versions(true).list("/srv/notes.txt").len(), 1);
    answer(cx, editor.window, "overwrite");
    wait(cx, "the save", |cx| !editor.dirty(cx));
    let kept = versions(true).list("/srv/notes.txt");
    assert_eq!(kept[0].read().unwrap(), b"somebody else wrote this");

    // Switched off, nothing more is kept.
    set(cx, versions(false));
    editor.type_and_save(cx, "z");
    wait(cx, "the save", |cx| !editor.dirty(cx));
    assert_eq!(versions(true).list("/srv/notes.txt").len(), 2);
}

#[gpui_kit::test]
fn a_file_is_not_changed_when_the_old_one_cannot_be_kept(cx: &mut TestAppContext) {
    let remote = remote();
    let data = tempfile::tempdir().unwrap();
    // A file where the folder should be.
    std::fs::write(data.path().join("file-versions"), "").unwrap();
    let editor = open_editor(cx, &remote, "/srv/notes.txt");
    editor.editor.update(cx, |editor, _| {
        editor.set_versions(Some(Versions::new(data.path(), "s", true)))
    });
    editor.type_and_save(cx, "x");
    wait(cx, "the refusal", |cx| {
        editor.editor.read_with(cx, |e, _| e.error().is_some())
    });
    assert!(editor.dirty(cx));
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"one\r\ntwo\r\n");
}

#[gpui_kit::test]
fn two_editors_with_one_file_do_not_overwrite_each_other(cx: &mut TestAppContext) {
    let remote = remote();
    let data = tempfile::tempdir().unwrap();
    let panel = open_panel(cx, &remote, false);
    versions_in(cx, &panel, data.path(), true);
    let opened = Rc::new(RefCell::new(Vec::<PathBuf>::new()));
    let seen = opened.clone();
    panel.panel.update(cx, |panel, _| {
        panel.set_launcher(Rc::new(move |_, path| {
            seen.borrow_mut().push(path.to_path_buf());
            Ok(())
        }))
    });
    panel.row(cx, "/srv/notes.txt");
    for (at, program) in ["C:/Zed/Zed.exe", "C:/N/notepad++.exe", "C:/Zed/Zed.exe"]
        .into_iter()
        .enumerate()
    {
        panel.panel.update(cx, |panel, cx| {
            panel.set_external_editor(Some(ExternalEditor::at(Path::new(program))), cx)
        });
        in_window(cx, panel.window, |window, cx| {
            window.dispatch_action(Box::new(OpenInEditor), cx)
        });
        wait(cx, "the launch", |_| opened.borrow().len() == at + 1);
    }
    let copies = opened.borrow().clone();
    // Each editor has a copy of its own and gets the same one again.
    assert_ne!(copies[0], copies[1]);
    assert_eq!(copies[0], copies[2]);

    // The same length, within one second: only the contents tell.
    std::fs::write(&copies[0], b"first").unwrap();
    std::fs::write(&copies[1], b"other").unwrap();
    let (one, two) = ("files-code-send-1", "files-code-send-2");
    wait(cx, "both buttons", |cx| {
        shown(cx, panel.window, one) && shown(cx, panel.window, two)
    });
    send_changes(cx, &panel, one);
    wait(cx, "the first file", |cx| {
        shown(cx, panel.window, "files-code-versions-1")
    });
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"first");
    send_changes(cx, &panel, two);
    wait(cx, "the question", |cx| shown(cx, panel.window, "reload"));
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"first");

    // Taking the server's file keeps the given up text among the versions.
    answer(cx, panel.window, "reload");
    wait(cx, "the server's file", |_| {
        std::fs::read(&copies[1]).is_ok_and(|data| data == b"first")
    });
    let kept = Versions::new(data.path(), "me@web-1:22", true).list("/srv/notes.txt");
    let kept: Vec<_> = kept.iter().map(|v| v.read().unwrap()).collect();
    assert_eq!(kept, [b"other".to_vec(), b"one\r\ntwo\r\n".to_vec()]);
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"first");
}

#[gpui_kit::test]
fn a_change_of_the_same_size_and_time_is_noticed(cx: &mut TestAppContext) {
    let remote = remote();
    let editor = open_editor(cx, &remote, "/srv/notes.txt");
    editor.type_and_save(cx, "a");
    wait(cx, "the save", |cx| !editor.dirty(cx));
    // As if another editor saved within the same second.
    let mut theirs = remote.file("/srv/notes.txt").unwrap();
    theirs[0] = b'b';
    remote.put("/srv/notes.txt", &theirs);
    editor.type_and_save(cx, "c");
    wait(cx, "the question", |cx| {
        shown(cx, editor.window, "overwrite")
    });
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), theirs);
    answer(cx, editor.window, "cancel");

    // Somebody saved the very same text: there is nothing to ask.
    let mine = editor.editor.read_with(cx, |e, cx| e.text(cx)).unwrap();
    remote.put("/srv/notes.txt", mine.replace('\n', "\r\n").as_bytes());
    press(cx, editor.window, keys("cmd-s", "ctrl-s"));
    wait(cx, "the save", |cx| !editor.dirty(cx));
    assert!(!shown(cx, editor.window, "overwrite"));
}

#[gpui_kit::test]
fn only_what_was_shown_is_sent(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let opened = Rc::new(RefCell::new(None::<PathBuf>));
    let seen = opened.clone();
    panel.panel.update(cx, |panel, cx| {
        let editor = ExternalEditor::at(Path::new("C:/Zed/Zed.exe"));
        panel.set_external_editor(Some(editor), cx);
        panel.set_launcher(Rc::new(move |_, path| {
            *seen.borrow_mut() = Some(path.to_path_buf());
            Ok(())
        }))
    });
    panel.row(cx, "/srv/notes.txt");
    in_window(cx, panel.window, |window, cx| {
        window.dispatch_action(Box::new(OpenInEditor), cx)
    });
    wait(cx, "the launch", |_| opened.borrow().is_some());
    let copy = opened.borrow().clone().unwrap();
    let arrow = "files-code-send-1";
    std::fs::write(&copy, b"shown").unwrap();
    wait(cx, "the arrow", |cx| shown(cx, panel.window, arrow));

    // Looking and leaving changes nothing, and the arrow stays.
    click(cx, panel.window, arrow);
    wait(cx, "the changes", |cx| shown(cx, panel.window, "diff"));
    answer(cx, panel.window, "cancel");
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"one\r\ntwo\r\n");
    assert!(shown(cx, panel.window, arrow));

    // Saved again while the question is open: that text was not agreed to.
    click(cx, panel.window, arrow);
    wait(cx, "the changes", |cx| shown(cx, panel.window, "diff"));
    std::fs::write(&copy, b"written later").unwrap();
    answer(cx, panel.window, "send");
    wait(cx, "the upload", |_| {
        remote.file("/srv/notes.txt").as_deref() == Some(b"shown")
    });
    wait(cx, "the arrow again", |cx| shown(cx, panel.window, arrow));
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"shown");
    std::fs::remove_dir_all(copy.parent().unwrap()).unwrap();
}

fn press_menu(cx: &mut TestAppContext, panel: &Panel, path: &str) {
    panel.row(cx, path);
    in_window(cx, panel.window, |window, cx| {
        window.dispatch_action(Box::new(crate::Permissions), cx)
    });
    wait(cx, "the rights", |cx| {
        shown(cx, panel.window, "rights-save")
    });
}

fn mode_of(remote: &Remote, path: &str) -> u32 {
    remote.server.state.fs.lock().unwrap().nodes[path].mode
}

#[gpui_kit::test]
fn the_columns_sort_the_files(cx: &mut TestAppContext) {
    let remote = remote();
    {
        let mut fs = remote.server.state.fs.lock().unwrap();
        fs.times.insert("/srv/data.bin".into(), 1_700_000_300);
        fs.times.insert("/srv/notes.txt".into(), 1_700_000_200);
    }
    let panel = open_panel(cx, &remote, false);
    let label = |cx: &mut TestAppContext, id: &'static str| {
        in_window(cx, panel.window, |window, cx| {
            window.render_frame(cx);
            window
                .try_find(id)
                .map(|found| found.label().unwrap().to_string())
        })
    };
    // A narrow panel shows one of the two columns.
    assert_eq!(label(cx, "files-sort-date"), None);
    click(cx, panel.window, "files-sort-size");
    assert_eq!(
        panel.names(cx),
        ["web", "notes.txt", "bom.txt", "data.bin"],
        "big files first, folders above them"
    );
    assert_eq!(
        label(cx, "files-sort-size").as_deref(),
        Some("Размер, сначала большие")
    );

    VisualTestContext::from_window(panel.window.into(), cx)
        .simulate_resize(size(px(500.), px(640.)));
    cx.run_until_parked();
    click(cx, panel.window, "files-sort-date");
    assert_eq!(panel.names(cx), ["web", "data.bin", "notes.txt", "bom.txt"]);
    click(cx, panel.window, "files-sort-date");
    assert_eq!(panel.names(cx), ["web", "bom.txt", "notes.txt", "data.bin"]);
    assert_eq!(
        label(cx, "files-sort-date").as_deref(),
        Some("Изменён, сначала старые")
    );
    let sort = FilesSort {
        by: SortBy::Modified,
        descending: false,
    };
    assert_eq!(
        panel.events.borrow().last(),
        Some(&FilesEvent::Sorted(sort))
    );

    // Narrow again: the column it is sorted by is the one that stays.
    VisualTestContext::from_window(panel.window.into(), cx)
        .simulate_resize(size(px(320.), px(640.)));
    cx.run_until_parked();
    assert!(label(cx, "files-sort-date").is_some());
    assert_eq!(label(cx, "files-sort-size"), None);
}

#[gpui_kit::test]
fn rights_are_changed_by_marks_and_by_number(cx: &mut TestAppContext) {
    let remote = remote();
    let path = "/srv/notes.txt";
    let set = |mode| {
        let mut fs = remote.server.state.fs.lock().unwrap();
        fs.nodes.get_mut(path).unwrap().mode = mode;
    };
    set(0o2644);
    let panel = open_panel(cx, &remote, false);

    // Nothing is sent by Enter while nothing is changed, nor by "Отмена".
    press_menu(cx, &panel, path);
    let name = |cx: &mut TestAppContext, id: &'static str| {
        in_window(cx, panel.window, |window, cx| {
            window.render_frame(cx);
            window.find(id).label().unwrap().to_string()
        })
    };
    wait(cx, "the owner", |cx| name(cx, "rights-user") == "deploy");
    // The server did not name the group.
    assert_eq!(name(cx, "rights-of-group"), "1000");
    press(cx, panel.window, "enter");
    assert!(shown(cx, panel.window, "rights-save"));
    click(cx, panel.window, "rights-others-read");
    answer(cx, panel.window, "rights-cancel");
    assert_eq!(mode_of(&remote, path), 0o2644);

    // The marks leave the special bits alone.
    press_menu(cx, &panel, path);
    click(cx, panel.window, "rights-group-write");
    click(cx, panel.window, "rights-others-read");
    answer(cx, panel.window, "rights-save");
    wait(cx, "the new rights", |_| mode_of(&remote, path) == 0o2660);

    press_menu(cx, &panel, path);
    press(cx, panel.window, keys("cmd-a", "ctrl-a"));
    type_text(cx, panel.window, "79");
    press(cx, panel.window, "enter");
    assert!(shown(cx, panel.window, "rights-save"), "not a mode");
    press(cx, panel.window, keys("cmd-a", "ctrl-a"));
    type_text(cx, panel.window, "755");
    press(cx, panel.window, "enter");
    wait(cx, "the typed rights", |_| mode_of(&remote, path) == 0o755);
    wait(cx, "the dialog to go", |cx| {
        !shown(cx, panel.window, "rights-save")
    });
    // What is in a folder keeps its rights.
    let inside = mode_of(&remote, "/srv/web/index.html");
    press_menu(cx, &panel, "/srv/web");
    click(cx, panel.window, "rights-others-run");
    answer(cx, panel.window, "rights-save");
    wait(cx, "the folder", |_| mode_of(&remote, "/srv/web") == 0o754);
    assert_eq!(mode_of(&remote, "/srv/web/index.html"), inside);
}

#[gpui_kit::test]
fn download_conflicts_and_links(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, true);
    let dir = remote.dir.path().join("downloads");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("notes.txt");
    std::fs::write(&path, b"old").unwrap();
    panel.row(cx, "/srv/notes.txt");
    for choice in ["skip", "cancel", "replace"] {
        panel.download(cx, dir.clone());
        wait(cx, "local conflict", |cx| {
            shown(cx, panel.window, "replace")
        });
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        answer(cx, panel.window, choice);
    }
    wait(cx, "replacement", |_| {
        std::fs::read(&path).unwrap() == b"one\r\ntwo\r\n"
    });
    #[cfg(unix)]
    {
        let outside = remote.dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("web")).unwrap();
        panel.row(cx, "/srv/web");
        panel.download(cx, dir.clone());
        wait(cx, "link", |cx| shown(cx, panel.window, "skip"));
        assert!(!shown(cx, panel.window, "replace"));
        answer(cx, panel.window, "skip");
        assert_eq!(outside.read_dir().unwrap().count(), 0);
    }
}

#[gpui_kit::test]
fn column_headers_reserve_space_for_size_and_arrow(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    for lang in boxfish_lang::Language::ALL {
        let _language = boxfish_lang::Here::new(lang);
        for width in [380., 570.] {
            VisualTestContext::from_window(panel.window.into(), cx)
                .simulate_resize(size(px(width), px(640.)));
            cx.run_until_parked();
            for id in ["files-sort-size", "files-sort-date", "files-sort-name"] {
                for _ in 0..2 {
                    click(cx, panel.window, id);
                    in_window(cx, panel.window, |window, cx| {
                        window.render_frame(cx);
                        let date = window.find("files-sort-date").bounds();
                        let size = window.find("files-sort-size").bounds();
                        assert!(size.right() - date.right() >= px(80.));
                        assert!(size.right() <= px(width));
                    });
                }
            }
        }
    }
}

#[gpui_kit::test]
fn merge_checks_nested_names(cx: &mut TestAppContext) {
    let remote = remote();
    {
        let mut fs = remote.server.state.fs.lock().unwrap();
        fs.add_file("/srv/web/index.html", b"remote");
        fs.add_link("/srv/alias", "/srv/web");
    }
    let panel = open_panel(cx, &remote, false);
    let dir = remote.dir.path().join("downloads");
    let web = dir.join("web");
    std::fs::create_dir_all(&web).unwrap();
    let index = web.join("index.html");
    std::fs::write(&index, b"local").unwrap();
    panel.upload(cx, web, ROOT);
    wait(cx, "merge", |cx| shown(cx, panel.window, "replace"));
    click(cx, panel.window, "replace");
    wait(cx, "nested conflict", |cx| {
        shown(cx, panel.window, "conflict:index.html")
    });
    answer(cx, panel.window, "skip");
    assert_eq!(remote.file("/srv/web/index.html").unwrap(), b"remote");
    panel.row(cx, "/srv/web");
    panel.download(cx, dir);
    wait(cx, "merge", |cx| shown(cx, panel.window, "replace"));
    click(cx, panel.window, "replace");
    wait(cx, "nested conflict", |cx| {
        shown(cx, panel.window, "conflict:index.html")
    });
    answer(cx, panel.window, "replace");
    wait(cx, "nested replacement", |_| {
        std::fs::read(&index).unwrap() == b"remote"
    });
}

#[gpui_kit::test]
fn chosen_upload_alias_is_pinned_and_file_links_can_be_replaced(cx: &mut TestAppContext) {
    let remote = remote();
    {
        let mut fs = remote.server.state.fs.lock().unwrap();
        fs.add_link("/srv/current", "/srv/web");
        fs.add_link("/srv/web/page", "/srv/web/index.html");
    }
    let panel = open_panel(cx, &remote, false);
    let path = remote.dir.path().join("page");
    std::fs::write(&path, b"new").unwrap();
    panel.upload(cx, path, "/srv/current");
    wait(cx, "file question", |cx| {
        shown(cx, panel.window, "skip") || !panel.states(cx).is_empty()
    });
    assert!(shown(cx, panel.window, "replace"));
    remote
        .server
        .state
        .fs
        .lock()
        .unwrap()
        .add_link("/srv/current", "/srv");
    answer(cx, panel.window, "replace");
    wait(cx, "link target", |_| {
        remote.file("/srv/web/index.html").as_deref() == Some(b"new")
    });
    assert_eq!(
        remote.sftp.stat("/srv/web/page").wait().unwrap().kind,
        FileKind::Symlink
    );
    assert!(remote.file("/srv/page").is_none());
}

#[cfg(unix)]
#[gpui_kit::test]
fn chosen_download_alias_is_pinned(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let dir = remote.dir.path();
    let alias = dir.join("current");
    let real = dir.join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::write(real.join("notes.txt"), b"old").unwrap();
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    panel.row(cx, "/srv/notes.txt");
    panel.download(cx, alias.clone());
    wait(cx, "file question", |cx| {
        shown(cx, panel.window, "skip") || !panel.states(cx).is_empty()
    });
    assert!(shown(cx, panel.window, "replace"));
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(dir, &alias).unwrap();
    answer(cx, panel.window, "replace");
    wait(cx, "under original folder", |_| {
        std::fs::read(real.join("notes.txt")).unwrap() == b"one\r\ntwo\r\n"
    });
    assert!(!dir.join("notes.txt").exists());
}

#[gpui_kit::test]
fn save_dialog_already_approved_the_name(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let path = remote.dir.path().join("saved");
    std::fs::write(&path, b"before").unwrap();
    in_window(cx, panel.window, |window, cx| {
        panel.panel.update(cx, |p, cx| {
            p.download_file("/srv/notes.txt".into(), window, cx)
        })
    });
    cx.simulate_new_path_selection(|_| Some(path.clone()));
    wait(cx, "native save", |cx| {
        shown(cx, panel.window, "replace") || !panel.states(cx).is_empty()
    });
    assert!(!shown(cx, panel.window, "replace"));
    wait(cx, "saved", |_| {
        std::fs::read(&path).unwrap() == b"one\r\ntwo\r\n"
    });
}

#[gpui_kit::test]
fn merged_folder_is_one_job(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let dir = remote.dir.path().join("saved");
    std::fs::create_dir_all(dir.join("web")).unwrap();
    panel.row(cx, "/srv/web");
    panel.download(cx, dir.clone());
    wait(cx, "merge", |cx| shown(cx, panel.window, "replace"));
    answer(cx, panel.window, "replace");
    wait(cx, "finished", |cx| {
        panel.states(cx).contains(&TransferState::Done)
    });
    assert_eq!(panel.states(cx), [TransferState::Done]);
    assert!(dir.join("web/css/site.css").exists());
    assert!(dir.join("web/index.html").exists());
}

#[gpui_kit::test]
fn merged_folder_for_all_includes_children(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let web = remote.dir.path().join("web");
    std::fs::create_dir_all(web.join("css")).unwrap();
    std::fs::write(web.join("index.html"), b"index").unwrap();
    std::fs::write(web.join("css/site.css"), b"css").unwrap();
    panel.upload(cx, web, ROOT);
    wait(cx, "merge", |cx| shown(cx, panel.window, "replace"));
    assert!(shown(cx, panel.window, "for-all"));
    click(cx, panel.window, "for-all");
    click(cx, panel.window, "replace");
    wait(cx, "one upload", |cx| {
        shown(cx, panel.window, "conflict:css")
            || shown(cx, panel.window, "conflict:index.html")
            || panel.states(cx).contains(&TransferState::Done)
    });
    assert_eq!(panel.states(cx), [TransferState::Done]);
    assert_eq!(remote.file("/srv/web/index.html").unwrap(), b"index");
    assert_eq!(remote.file("/srv/web/css/site.css").unwrap(), b"css");
}

#[gpui_kit::test]
fn cancelling_nested_conflict_precedes_all_writes(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let dir = remote.dir.path().join("saved");
    std::fs::create_dir_all(dir.join("web")).unwrap();
    std::fs::write(dir.join("web/index.html"), b"old").unwrap();
    panel.row(cx, "/srv/web");
    ctrl_click(cx, panel.window, "row:/srv/notes.txt");
    panel.download(cx, dir.clone());
    wait(cx, "merge", |cx| shown(cx, panel.window, "replace"));
    click(cx, panel.window, "replace");
    wait(cx, "nested question", |cx| {
        shown(cx, panel.window, "conflict:index.html")
    });
    answer(cx, panel.window, "cancel");
    assert!(panel.states(cx).is_empty());
    assert!(!dir.join("notes.txt").exists());
    assert!(!dir.join("web/css").exists());
    assert_eq!(std::fs::read(dir.join("web/index.html")).unwrap(), b"old");
}

#[cfg(unix)]
#[gpui_kit::test]
fn local_folder_alias_opens_in_the_tree(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let dir = remote.dir.path();
    std::fs::create_dir(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub/example"), b"example").unwrap();
    std::os::unix::fs::symlink(dir.join("sub"), dir.join("alias")).unwrap();
    let local = panel
        .panel
        .update(cx, |p, cx| cx.new(|cx| p.computer(dir, cx)));
    let window = cx.open_window(size(px(400.), px(600.)), |window, cx| {
        Root::new(local.clone(), window, cx)
    });
    let path = format!("{}/alias", dir.display());
    wait(cx, "alias", |cx| shown(cx, window, format!("row:{path}")));
    click(cx, window, format!("row:{path}"));
    wait(cx, "child of alias", |cx| {
        shown(cx, window, format!("row:{path}/example"))
    });
}

#[cfg(unix)]
#[gpui_kit::test]
fn denied_local_folder_retries_only_on_request(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let dir = remote.dir.path().join("restricted");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(dir.join("available"), b"example").unwrap();
    let permissions = std::fs::metadata(&dir).unwrap().permissions();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    let local = panel
        .panel
        .update(cx, |p, cx| cx.new(|cx| p.computer(&dir, cx)));
    let window = cx.open_window(size(px(420.), px(640.)), |window, cx| {
        Root::new(local.clone(), window, cx)
    });
    wait(cx, "permission error", |cx| {
        shown(cx, window, "files-error") && shown(cx, window, "files-retry")
    });
    std::fs::set_permissions(&dir, permissions).unwrap();
    local.update(cx, |p, cx| p.refresh_visible(cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(shown(cx, window, "files-retry"));
    click(cx, window, "files-retry");
    wait(cx, "retry", |cx| {
        shown(cx, window, format!("row:{}/available", dir.display()))
    });
    assert!(!shown(cx, window, "files-error"));
}

#[gpui_kit::test]
fn merged_roots_ask_one_at_a_time(cx: &mut TestAppContext) {
    let remote = remote();
    let mut folders = Vec::new();
    for name in ["first", "second"] {
        let path = remote.dir.path().join(name);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join(format!("{name}.txt")), b"new").unwrap();
        folders.push(path);
        let mut fs = remote.server.state.fs.lock().unwrap();
        fs.add_dir(&format!("/srv/{name}"));
        fs.add_file(&format!("/srv/{name}/{name}.txt"), b"old");
    }
    let panel = open_panel(cx, &remote, false);
    in_window(cx, panel.window, |window, cx| {
        panel
            .panel
            .update(cx, |p, cx| p.upload_paths(folders, ROOT.into(), window, cx))
    });
    for name in ["first", "second", "first.txt", "second.txt"] {
        wait(cx, "next conflict", |cx| {
            shown(cx, panel.window, format!("conflict:{name}"))
        });
        assert!(panel.states(cx).is_empty());
        assert_eq!(remote.file("/srv/first/first.txt").unwrap(), b"old");
        click(cx, panel.window, "replace");
        // The outgoing dialog remains mounted through its exit animation.
        wait(cx, "previous dialog to leave", |cx| {
            !shown(cx, panel.window, format!("conflict:{name}"))
        });
    }
    wait(cx, "two roots", |cx| {
        panel.states(cx) == [TransferState::Done, TransferState::Done]
    });
    assert_eq!(remote.file("/srv/first/first.txt").unwrap(), b"new");
    assert_eq!(remote.file("/srv/second/second.txt").unwrap(), b"new");
}

#[gpui_kit::test]
fn merged_upload_refuses_nested_links_even_when_listing_follows_them(cx: &mut TestAppContext) {
    let remote = remote_through(
        ServerOptions {
            listing_follows_links: true,
            ..Default::default()
        },
        None,
    );
    {
        let mut fs = remote.server.state.fs.lock().unwrap();
        fs.add_dir("/srv/other");
        fs.add_file("/srv/other/file", b"old");
        fs.add_link("/srv/web/link", "/srv/other");
        fs.add_link("/srv/web/file", "/srv/other/file");
    }
    let panel = open_panel(cx, &remote, false);
    let web = remote.dir.path().join("web");
    std::fs::create_dir_all(web.join("link")).unwrap();
    std::fs::write(web.join("file"), b"new").unwrap();
    std::fs::write(web.join("link/new"), b"new").unwrap();
    panel.upload(cx, web, ROOT);
    wait(cx, "merge", |cx| shown(cx, panel.window, "replace"));
    click(cx, panel.window, "for-all");
    click(cx, panel.window, "replace");
    wait(cx, "unsafe nested replacement", |cx| {
        shown(cx, panel.window, "skip") && !shown(cx, panel.window, "replace")
    });
    click(cx, panel.window, "for-all");
    answer(cx, panel.window, "skip");
    assert!(panel.states(cx).is_empty());
    assert_eq!(remote.file("/srv/other/file").unwrap(), b"old");
    assert!(!remote.exists("/srv/other/new"));
}

#[gpui_kit::test]
fn save_dialog_free_name_stays_exclusive(cx: &mut TestAppContext) {
    let slow = Arc::new(AtomicBool::new(false));
    let remote = remote_through(ServerOptions::default(), Some(slow.clone()));
    remote.put("/srv/log", &vec![7; 1024 * 1024]);
    let panel = open_panel(cx, &remote, false);
    let path = remote.dir.path().join("saved");
    in_window(cx, panel.window, |window, cx| {
        panel
            .panel
            .update(cx, |p, cx| p.download_file("/srv/log".into(), window, cx))
    });
    slow.store(true, Ordering::Relaxed);
    cx.simulate_new_path_selection(|_| Some(path.clone()));
    // Total is set only once the picker result has been inspected.
    wait(cx, "download started", |cx| {
        panel
            .panel
            .read_with(cx, |p, _| p.transfers().iter().any(|t| t.total > 0))
    });
    std::fs::File::create_new(&path)
        .unwrap()
        .write_all(b"late")
        .unwrap();
    slow.store(false, Ordering::Relaxed);
    wait(cx, "late conflict", |cx| {
        matches!(panel.states(cx).as_slice(), [TransferState::Failed(_)])
    });
    assert_eq!(std::fs::read(path).unwrap(), b"late");
}

#[cfg(unix)]
#[gpui_kit::test]
fn merged_download_does_not_enter_a_nested_link(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let dir = remote.dir.path();
    let outside = dir.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::create_dir(dir.join("web")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("web/css")).unwrap();
    panel.row(cx, "/srv/web");
    panel.download(cx, dir.into());
    wait(cx, "merge", |cx| shown(cx, panel.window, "replace"));
    click(cx, panel.window, "for-all");
    click(cx, panel.window, "replace");
    wait(cx, "nested link", |cx| {
        shown(cx, panel.window, "conflict:css") && !shown(cx, panel.window, "replace")
    });
    answer(cx, panel.window, "skip");
    wait(cx, "one folder", |cx| {
        panel.states(cx) == [TransferState::Done]
    });
    assert_eq!(outside.read_dir().unwrap().count(), 0);
    assert_eq!(std::fs::read(dir.join("web/index.html")).unwrap(), b"<p>\n");
}

#[gpui_kit::test]
fn drive_menu_keyboard_back_and_missing_disk(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    assert!(!shown(cx, panel.window, "files-drives"));
    let home = remote.dir.path().join("demo");
    let disk = remote.dir.path().join("disk");
    std::fs::create_dir(&home).unwrap();
    std::fs::create_dir(&disk).unwrap();
    std::fs::write(home.join("home.txt"), b"home").unwrap();
    let local = panel
        .panel
        .update(cx, |p, cx| cx.new(|cx| p.computer(&home, cx)));
    let root = local.read_with(cx, |p, _| p.root().to_owned());
    let mount = format!("{}/disk", crate::paths::parent(&root));
    local.update(cx, |p, _| {
        p.test_drives = Some(vec![("Demo".into(), mount.clone())])
    });
    let window = cx.open_window(size(px(320.), px(500.)), |window, cx| {
        Root::new(local.clone(), window, cx)
    });
    wait(cx, "local files", |cx| {
        shown(cx, window, format!("row:{root}/home.txt"))
    });
    in_window(cx, window, |window, cx| {
        window.render_frame(cx);
        let home = window.find("files-home").bounds();
        let drives = window.find("files-drives").bounds();
        assert!(drives.left() >= home.right());
        assert!(window.find("files-collapse").bounds().right() <= px(320.));
    });
    click(cx, window, "files-drives");
    wait(cx, "drives", |cx| shown(cx, window, "popup-menu"));
    std::fs::remove_dir(&disk).unwrap();
    for key in ["down", "down", "enter"] {
        press(cx, window, key);
    }
    wait(cx, "disconnected disk", |cx| {
        shown(cx, window, "files-retry")
    });
    assert_eq!(local.read_with(cx, |p, _| p.root().to_owned()), mount);
    std::fs::create_dir(&disk).unwrap();
    std::fs::write(disk.join("restored"), b"data").unwrap();
    click(cx, window, "files-retry");
    wait(cx, "reconnected disk", |cx| {
        shown(cx, window, format!("row:{mount}/restored"))
    });
    click(cx, window, "files-back");
    wait(cx, "back", |cx| {
        shown(cx, window, format!("row:{root}/home.txt"))
    });
    click(cx, window, format!("row:{root}/home.txt"));
    press(cx, window, "alt-d");
    assert!(shown(cx, window, "popup-menu"));
    press(cx, window, "escape");
    assert!(!shown(cx, window, "popup-menu"));
}

#[cfg(unix)]
#[gpui_kit::test]
fn disappearing_drive_aborts_upload_before_publication(cx: &mut TestAppContext) {
    let slow = Arc::new(AtomicBool::new(false));
    let remote = remote_through(ServerOptions::default(), Some(slow.clone()));
    let panel = open_panel(cx, &remote, false);
    let disk = remote.dir.path().join("mount");
    std::fs::create_dir(&disk).unwrap();
    let source = disk.join("notes.txt");
    std::fs::write(&source, vec![7; 4 * 1024 * 1024]).unwrap();
    panel.upload(cx, source, ROOT);
    wait(cx, "confirm", |cx| shown(cx, panel.window, "replace"));
    slow.store(true, Ordering::Relaxed);
    answer(cx, panel.window, "replace");
    wait(cx, "transfer in progress", |cx| {
        panel.panel.read_with(cx, |p, _| {
            p.transfers().iter().any(|t| t.done > 0 && t.done < t.total)
        })
    });
    // Like a disconnected mount, the path goes away even if the open
    // descriptor still supplies cached bytes.
    std::fs::rename(&disk, remote.dir.path().join("detached")).unwrap();
    slow.store(false, Ordering::Relaxed);
    wait(cx, "transfer stopped", |cx| {
        !panel.states(cx).contains(&TransferState::Running)
    });
    assert!(matches!(
        panel.states(cx).as_slice(),
        [TransferState::Failed(_)]
    ));
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"one\r\ntwo\r\n");
    wait(cx, "temporary file removed", |_| {
        leftovers(&remote).is_empty()
    });
}

fn computer_panel(cx: &mut TestAppContext, remote: &Remote, home: &Path) -> Panel {
    let server = open_panel(cx, remote, false);
    let panel = server
        .panel
        .update(cx, |p, cx| cx.new(|cx| p.computer(home, cx)));
    let window = cx.open_window(size(px(520.), px(640.)), |window, cx| {
        Root::new(panel.clone(), window, cx)
    });
    let opened = Panel {
        window,
        panel,
        events: Rc::default(),
    };
    wait(cx, "local folder", |cx| !opened.names(cx).is_empty());
    opened
}

#[gpui_kit::test]
fn computer_inline_names_are_exclusive(cx: &mut TestAppContext) {
    let remote = remote();
    let home = remote.dir.path().join("demo");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("draft.txt"), b"mine").unwrap();
    let panel = computer_panel(cx, &remote, &home);
    let root = panel.panel.read_with(cx, |p, _| p.root().to_string());
    panel.row(cx, &format!("{root}/draft.txt"));
    press(cx, panel.window, "f2");
    type_text(cx, panel.window, "DRAFT");
    press(cx, panel.window, "enter");
    wait(cx, "case only rename", |cx| {
        panel.names(cx) == ["DRAFT.txt"]
    });
    press(cx, panel.window, "f2");
    type_text(cx, panel.window, "late");
    std::fs::write(home.join("late.txt"), b"theirs").unwrap();
    press(cx, panel.window, "enter");
    wait(cx, "late collision", |cx| {
        matches!(panel.states(cx).last(), Some(TransferState::Failed(_)))
    });
    assert_eq!(std::fs::read(home.join("DRAFT.txt")).unwrap(), b"mine");
    assert_eq!(std::fs::read(home.join("late.txt")).unwrap(), b"theirs");
    click(cx, panel.window, "files-new-folder");
    type_text(cx, panel.window, "folder");
    press(cx, panel.window, "enter");
    wait(cx, "local folder", |cx| {
        panel.selected(cx) == [format!("{root}/folder")]
    });
    assert!(home.join("folder").is_dir());
    panel.row(cx, &format!("{root}/DRAFT.txt"));
    click(cx, panel.window, "files-new-folder");
    type_text(cx, panel.window, "late.txt");
    press(cx, panel.window, "enter");
    assert_eq!(std::fs::read(home.join("late.txt")).unwrap(), b"theirs");
}

#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn computer_rights_change_only_the_selected_entry(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let remote = remote();
    let home = remote.dir.path().join("demo");
    let folder = home.join("folder");
    std::fs::create_dir_all(&folder).unwrap();
    let child = folder.join("file");
    std::fs::write(&child, b"data").unwrap();
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let child_mode = mode(&child);
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    let panel = computer_panel(cx, &remote, &home);
    press_menu(cx, &panel, folder.to_str().unwrap());
    press(cx, panel.window, "cmd-a");
    type_text(cx, panel.window, "750");
    answer(cx, panel.window, "rights-save");
    wait(cx, "local rights", |_| mode(&folder) == 0o750);
    assert_eq!(mode(&child), child_mode);
}

#[gpui_kit::test]
fn computer_delete_asks_and_never_falls_back(cx: &mut TestAppContext) {
    let remote = remote();
    let home = remote.dir.path().join("demo");
    std::fs::create_dir(&home).unwrap();
    let file = home.join("notes.txt");
    std::fs::write(&file, b"local").unwrap();
    let panel = computer_panel(cx, &remote, &home);
    let root = panel.panel.read_with(cx, |p, _| p.root().to_owned());
    panel.row(cx, &format!("{root}/notes.txt"));
    press(cx, panel.window, "delete");
    assert!(shown(cx, panel.window, "trash-local"));
    assert!(!shown(cx, panel.window, "delete"));
    answer(cx, panel.window, "cancel");
    assert_eq!(std::fs::read(&file).unwrap(), b"local");
    // No configured mock bin simulates an unavailable trash service.
    press(cx, panel.window, keys("cmd-backspace", "delete"));
    answer(cx, panel.window, "trash-local");
    wait(cx, "trash refused", |cx| {
        matches!(panel.states(cx).last(), Some(TransferState::Failed(_)))
    });
    assert_eq!(std::fs::read(&file).unwrap(), b"local");
    let trash = remote.dir.path().join("mock-trash");
    std::fs::create_dir(&trash).unwrap();
    panel
        .panel
        .update(cx, |p, _| p.test_trash = Some(trash.clone()));
    panel.row(cx, &format!("{root}/notes.txt"));
    press(cx, panel.window, "delete");
    assert!(file.exists());
    answer(cx, panel.window, "trash-local");
    wait(cx, "moved to mock trash", |cx| panel.names(cx).is_empty());
    assert_eq!(std::fs::read(trash.join("notes.txt")).unwrap(), b"local");
    assert_eq!(remote.file("/srv/notes.txt").unwrap(), b"one\r\ntwo\r\n");
}

#[gpui_kit::test]
fn computer_delete_goes_past_a_refusal_and_reports_once(cx: &mut TestAppContext) {
    let remote = remote();
    let home = remote.dir.path().join("demo");
    std::fs::create_dir(&home).unwrap();
    let names = ["a.txt", "b.txt", "c.txt", "d.txt"];
    for name in names {
        std::fs::write(home.join(name), b"local").unwrap();
    }
    let trash = remote.dir.path().join("mock-trash");
    // A folder of the same name makes the mock bin refuse a file.
    for name in ["a.txt", "c.txt"] {
        std::fs::create_dir_all(trash.join(name)).unwrap();
    }
    let panel = computer_panel(cx, &remote, &home);
    let root = panel.panel.read_with(cx, |p, _| p.root().to_owned());
    panel
        .panel
        .update(cx, |p, _| p.test_trash = Some(trash.clone()));
    panel.row(cx, &format!("{root}/a.txt"));
    for name in &names[1..] {
        ctrl_click(cx, panel.window, &format!("row:{root}/{name}"));
    }
    press(cx, panel.window, "delete");
    answer(cx, panel.window, "trash-local");
    wait(cx, "the rest moved", |cx| {
        panel.names(cx) == ["a.txt", "c.txt"]
    });
    let jobs = panel.panel.read_with(cx, |p, _| p.transfers());
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].name, "Не перемещено: 2 из 4");
    assert_eq!(
        jobs[0].state,
        TransferState::Failed(
            "Не удалось переместить в Корзину: «a.txt», «c.txt». Проверь доступ к папке и диску."
                .into()
        )
    );
}

#[gpui_kit::test]
fn computer_folder_that_is_gone_is_called_missing(cx: &mut TestAppContext) {
    let remote = remote();
    let home = remote.dir.path().join("demo");
    std::fs::create_dir_all(home.join("gone")).unwrap();
    let panel = computer_panel(cx, &remote, &home);
    let root = panel.panel.read_with(cx, |p, _| p.root().to_owned());
    std::fs::remove_dir(home.join("gone")).unwrap();
    panel
        .panel
        .update(cx, |p, cx| p.visit(format!("{root}/gone"), cx));
    wait(cx, "error", |cx| shown(cx, panel.window, "files-error"));
    assert_eq!(
        label(cx, panel.window, "files-error").as_deref(),
        Some(t!("Такой папки нет"))
    );
}

#[cfg(unix)]
#[gpui_kit::test]
fn computer_trash_moves_links_and_whole_folders(cx: &mut TestAppContext) {
    let remote = remote();
    let home = remote.dir.path().join("demo");
    let folder = home.join("folder");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("example"), b"data").unwrap();
    let target = remote.local("outside", b"keep");
    std::os::unix::fs::symlink(&target, home.join("link")).unwrap();
    let trash = remote.dir.path().join("mock-trash");
    std::fs::create_dir(&trash).unwrap();
    let panel = computer_panel(cx, &remote, &home);
    panel
        .panel
        .update(cx, |p, _| p.test_trash = Some(trash.clone()));
    panel.row(cx, folder.to_str().unwrap());
    ctrl_click(cx, panel.window, &format!("row:{}/link", home.display()));
    press(cx, panel.window, "delete");
    answer(cx, panel.window, "trash-local");
    wait(cx, "both roots moved", |cx| panel.names(cx).is_empty());
    assert!(trash.join("link").is_symlink());
    assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    assert_eq!(
        std::fs::read(trash.join("folder/example")).unwrap(),
        b"data"
    );
}

#[gpui_kit::test]
fn computer_home_refuses_delete_and_rename(cx: &mut TestAppContext) {
    let remote = remote();
    let home = remote.dir.path().join("demo");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("example"), b"local").unwrap();
    let panel = computer_panel(cx, &remote, &home);
    let root = panel.panel.read_with(cx, |p, _| p.root().to_owned());
    click(cx, panel.window, "files-parent");
    wait(cx, "home folder entry", |cx| {
        shown(cx, panel.window, format!("row:{root}"))
    });
    panel.row(cx, &root);
    press(cx, panel.window, "delete");
    assert!(!shown(cx, panel.window, "trash-local"));
    press(cx, panel.window, "f2");
    type_text(cx, panel.window, "changed");
    press(cx, panel.window, "enter");
    assert!(home.exists());
    assert!(!remote.dir.path().join("changed").exists());
}

#[gpui_kit::test]
fn computer_new_file_is_empty_and_never_overwrites(cx: &mut TestAppContext) {
    let remote = remote();
    let home = remote.dir.path().join("demo");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("draft.txt"), b"mine").unwrap();
    let panel = computer_panel(cx, &remote, &home);
    let root = panel.panel.read_with(cx, |p, _| p.root().to_string());
    let create = |cx: &mut TestAppContext, name: &str| {
        click(cx, panel.window, "files-new-file");
        type_text(cx, panel.window, name);
        press(cx, panel.window, "enter");
    };

    create(cx, "todo.txt");
    wait(cx, "the file", |cx| {
        panel.selected(cx) == [format!("{root}/todo.txt")]
    });
    assert_eq!(std::fs::read(home.join("todo.txt")).unwrap(), b"");

    create(cx, "draft.txt");
    assert!(matches!(
        panel.states(cx).last(),
        Some(TransferState::Failed(_))
    ));
    assert_eq!(std::fs::read(home.join("draft.txt")).unwrap(), b"mine");

    // Names that appear after the folder was read, a dangling link included.
    std::fs::write(home.join("late.txt"), b"theirs").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("nowhere", home.join("link")).unwrap();
    let late: &[&str] = if cfg!(unix) {
        &["late.txt", "link"]
    } else {
        &["late.txt"]
    };
    for name in late {
        let failures = panel.states(cx).len();
        create(cx, name);
        wait(cx, "late collision", |cx| {
            panel.states(cx).len() > failures
                && matches!(panel.states(cx).last(), Some(TransferState::Failed(_)))
        });
    }
    assert_eq!(std::fs::read(home.join("late.txt")).unwrap(), b"theirs");
    #[cfg(unix)]
    {
        assert_eq!(
            std::fs::read_link(home.join("link")).unwrap(),
            Path::new("nowhere")
        );
        assert!(!home.join("nowhere").exists());
    }
}

#[gpui_kit::test]
fn computer_menu_offers_a_new_file(cx: &mut TestAppContext) {
    let remote = remote();
    let home = remote.dir.path().join("demo");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("draft.txt"), b"mine").unwrap();
    let panel = computer_panel(cx, &remote, &home);
    let root = panel.panel.read_with(cx, |p, _| p.root().to_string());
    // The items above "New file": with a file selected and on empty space.
    for (target, downs, name) in [
        (format!("row:{root}/draft.txt"), 4, "selected.txt"),
        ("files-tree".to_string(), 3, "empty.txt"),
    ] {
        in_window(cx, panel.window, |window, cx| {
            window.render_frame(cx);
            window.right_click(SharedString::from(target), cx);
        });
        wait(cx, "the menu", |cx| shown(cx, panel.window, "popup-menu"));
        for _ in 0..downs {
            press(cx, panel.window, "down");
        }
        press(cx, panel.window, "enter");
        type_text(cx, panel.window, name);
        press(cx, panel.window, "enter");
        wait(cx, "the file", |cx| {
            panel.selected(cx) == [format!("{root}/{name}")]
        });
        assert_eq!(std::fs::read(home.join(name)).unwrap(), b"");
    }
}

#[gpui_kit::test]
fn new_file_button_fits_the_narrowest_panels(cx: &mut TestAppContext) {
    let remote = remote();
    let home = remote.dir.path().join("demo");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(home.join("draft.txt"), b"mine").unwrap();
    let server = open_panel(cx, &remote, false);
    let computer = computer_panel(cx, &remote, &home);
    for panel in [&server, &computer] {
        let width = px(crate::MIN_WIDTH);
        cx.simulate_window_resize(panel.window.into(), size(width, px(500.)));
        // The first frame measures the panel, the next one is laid out for it.
        in_window(cx, panel.window, |window, cx| window.render_frame(cx));
        cx.run_until_parked();
        in_window(cx, panel.window, |window, cx| {
            window.render_frame(cx);
            let new_file = window.find("files-new-file").bounds();
            assert!(new_file.right() <= window.find("files-new-folder").bounds().left());
            let right = window.find("files-collapse").bounds().right();
            assert!(right <= width, "{right:?}");
        });
    }
    // On the server the button makes the file there.
    click(cx, server.window, "files-new-file");
    type_text(cx, server.window, "todo.txt");
    press(cx, server.window, "enter");
    wait(cx, "the file", |_| remote.exists("/srv/todo.txt"));
}

/// Plays the owner of the panel: keeps the list and hands it back.
fn keep_favorites(cx: &mut TestAppContext, panel: &Entity<FilesPanel>) -> Rc<RefCell<Vec<String>>> {
    let kept = Rc::new(RefCell::new(Vec::new()));
    let list = kept.clone();
    cx.update(|cx| {
        cx.subscribe(panel, move |panel, event: &FilesEvent, cx| {
            if let FilesEvent::Favorite { path, on } = event {
                boxfish_core::model::set_favorite(&mut list.borrow_mut(), path, *on);
                let folders = list.borrow().clone();
                panel.update(cx, |panel, cx| panel.set_favorites(Some(folders), cx));
            }
        })
        .detach()
    });
    kept
}

fn root_of(cx: &mut TestAppContext, panel: &Entity<FilesPanel>) -> String {
    panel.read_with(cx, |panel, _| panel.root().to_string())
}

fn star(cx: &mut TestAppContext, window: WindowHandle<Root>) {
    click(cx, window, "files-favorite-star");
}

fn label(cx: &mut TestAppContext, window: WindowHandle<Root>, id: &str) -> Option<String> {
    let id = SharedString::from(id.to_string());
    in_window(cx, window, |window, cx| {
        window.render_frame(cx);
        window
            .try_find(id)
            .and_then(|found| found.label().map(str::to_string))
    })
}

/// The full paths of the rows of the open list.
fn listed(cx: &mut TestAppContext, window: WindowHandle<Root>) -> Vec<String> {
    (0..)
        .map_while(|at| label(cx, window, &format!("files-favorite-{at}")))
        .collect()
}

fn give(cx: &mut TestAppContext, panel: &Entity<FilesPanel>, folders: &[&str]) {
    let folders = folders.iter().map(|path| path.to_string()).collect();
    panel.update(cx, |panel, cx| panel.set_favorites(Some(folders), cx));
}

#[gpui_kit::test]
fn a_favorite_folder_is_added_opened_and_removed(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let kept = keep_favorites(cx, &panel.panel);
    let window = panel.window;
    panel
        .panel
        .update(cx, |p, cx| p.set_root("/srv/web".into(), cx));
    cx.run_until_parked();
    star(cx, window);
    assert_eq!(*kept.borrow(), ["/srv/web"]);

    panel.panel.update(cx, |p, cx| p.set_root(ROOT.into(), cx));
    wait(cx, "the start folder", |cx| !panel.names(cx).is_empty());
    click(cx, window, "files-favorites");
    click(cx, window, "files-favorite-0");
    assert_eq!(root_of(cx, &panel.panel), "/srv/web");
    assert!(!shown(cx, window, "files-favorites-list"));
    click(cx, window, "files-back");
    assert_eq!(root_of(cx, &panel.panel), ROOT);

    // The arrow closes what it has opened.
    click(cx, window, "files-favorites");
    assert!(shown(cx, window, "files-favorites-list"));
    click(cx, window, "files-favorites");
    assert!(!shown(cx, window, "files-favorites-list"));

    // The star takes off what it has added.
    star(cx, window);
    assert_eq!(*kept.borrow(), ["/srv/web", ROOT]);
    star(cx, window);
    assert_eq!(*kept.borrow(), ["/srv/web"]);
}

#[gpui_kit::test]
fn the_list_is_searched_and_stays_open_after_the_cross(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let kept = keep_favorites(cx, &panel.panel);
    let window = panel.window;
    click(cx, window, "files-favorites");
    assert!(shown(cx, window, "files-favorites-note"));
    press(cx, window, "escape");

    let folders = [
        "/srv/web",
        "/home/tester/shop/logs",
        "/home/tester/blog/logs",
        "/var/www/Logs-old",
    ];
    give(cx, &panel.panel, &folders);
    *kept.borrow_mut() = folders.map(String::from).to_vec();
    click(cx, window, "files-favorites");
    // The keyboard is in the search at once; the name and the path count.
    type_text(cx, window, "LOGS");
    assert_eq!(listed(cx, window), folders[1..]);
    press(cx, window, "escape");
    click(cx, window, "files-favorites");
    type_text(cx, window, "home/tester/blog");
    assert_eq!(listed(cx, window), [folders[2]]);
    press(cx, window, "escape");
    click(cx, window, "files-favorites");
    type_text(cx, window, "no such");
    assert!(listed(cx, window).is_empty());
    assert_eq!(
        label(cx, window, "files-favorites-note").as_deref(),
        Some(t!("Ничего не найдено"))
    );
    press(cx, window, "escape");

    click(cx, window, "files-favorites");
    type_text(cx, window, "logs");
    click(cx, window, "files-unfavorite-0");
    assert!(shown(cx, window, "files-favorites-list"));
    assert_eq!(listed(cx, window), folders[2..]);
    assert_eq!(root_of(cx, &panel.panel), ROOT);
    // The keyboard stays in the search.
    type_text(cx, window, "-");
    assert_eq!(listed(cx, window), [folders[3]]);
}

#[gpui_kit::test]
fn the_keyboard_walks_the_list_and_returns_to_the_files(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let window = panel.window;
    give(cx, &panel.panel, &["/srv/web", "/srv/web/css"]);
    click(cx, window, "files-favorites");
    press(cx, window, "escape");
    assert!(!shown(cx, window, "files-favorites-list"));
    // The files have the keyboard again.
    press(cx, window, "down");
    assert_eq!(panel.selected(cx), ["/srv/web"]);

    click(cx, window, "files-favorites");
    for key in ["down", "down", "down", "up", "down", "enter"] {
        press(cx, window, key);
    }
    assert_eq!(root_of(cx, &panel.panel), "/srv/web/css");
    assert!(!shown(cx, window, "files-favorites-list"));
}

#[gpui_kit::test]
fn a_low_narrow_panel_keeps_the_path_line_and_scrolls_the_list(cx: &mut TestAppContext) {
    let remote = remote();
    init(cx);
    let mut view = None;
    let sftp = remote.sftp.clone();
    let width = px(crate::MIN_WIDTH - 6.);
    let height = px(320.);
    let window = cx.open_window(size(width, height), |window, cx: &mut Context<Root>| {
        let panel = cx.new(|cx| FilesPanel::new(sftp, "web-1", false, window, cx));
        view = Some(panel.clone());
        Root::new(panel, window, cx)
    });
    let server = view.unwrap();
    wait(cx, "the server", |cx| shown(cx, window, "files-collapse"));
    let folders: Vec<String> = (0..25)
        .map(|n| format!("/srv/sites/customer-portal/releases/{n}/storage/logs"))
        .collect();
    server.update(cx, |p, cx| p.set_favorites(Some(folders.clone()), cx));
    click(cx, window, "files-favorites");
    in_window(cx, window, |window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
        for id in ["files-collapse", "files-favorite-star", "files-favorites"] {
            assert!(window.find(id).bounds().right() <= width, "{id}");
        }
        let star = window.find("files-favorite-star").bounds();
        let path = window.find("files-path").bounds();
        assert!(path.right() <= star.left());
        let list = window.find("files-favorites-list").bounds();
        assert!(list.top() >= star.bottom());
        assert!(list.bottom() <= height);
        assert!(window.try_find("files-favorite-24").is_none());
    });
    for _ in 0..24 {
        press(cx, window, "down");
    }
    assert!(shown(cx, window, "files-favorite-24"));
    press(cx, window, "enter");
    wait(cx, "the error", |cx| shown(cx, window, "files-error"));
    assert_eq!(root_of(cx, &server), folders[24]);
}

#[gpui_kit::test]
fn the_menu_of_one_folder_marks_it_and_a_gone_folder_stays(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let kept = keep_favorites(cx, &panel.panel);
    let window = panel.window;
    let act = |cx: &mut TestAppContext, action: Box<dyn gpui_kit::Action>| {
        in_window(cx, window, |window, cx| window.dispatch_action(action, cx));
        cx.run_until_parked();
    };
    // Files and several rows have no such entry.
    panel.row(cx, "/srv/notes.txt");
    act(cx, Box::new(crate::AddFavorite));
    assert!(kept.borrow().is_empty());

    panel.row(cx, "/srv/web");
    act(cx, Box::new(crate::AddFavorite));
    act(cx, Box::new(crate::AddFavorite));
    assert_eq!(*kept.borrow(), ["/srv/web"]);
    act(cx, Box::new(crate::RemoveFavorite));
    assert!(kept.borrow().is_empty());

    panel.panel.update(cx, |p, cx| {
        p.set_favorites(Some(vec!["/srv/gone".into()]), cx)
    });
    *kept.borrow_mut() = vec!["/srv/gone".into()];
    click(cx, window, "files-favorites");
    click(cx, window, "files-favorite-0");
    wait(cx, "the error", |cx| shown(cx, window, "files-error"));
    assert_eq!(*kept.borrow(), ["/srv/gone"]);
    click(cx, window, "files-back");
    assert_eq!(root_of(cx, &panel.panel), ROOT);
}

#[gpui_kit::test]
fn the_computer_has_favorites_of_its_own(cx: &mut TestAppContext) {
    let remote = remote();
    let server = open_panel(cx, &remote, false).panel;
    let home = remote.dir.path().join("demo");
    std::fs::create_dir_all(home.join("work")).unwrap();
    let local = server.update(cx, |p, cx| cx.new(|cx| p.computer(&home, cx)));
    let kept = keep_favorites(cx, &local);
    let view = local.clone();
    let window = cx.open_window(
        size(px(320.), px(640.)),
        |window, cx: &mut Context<Root>| Root::new(view, window, cx),
    );
    let start = root_of(cx, &local);
    let work = format!("{start}/work");
    local.update(cx, |p, cx| p.set_root(work.clone(), cx));
    cx.run_until_parked();
    star(cx, window);
    assert_eq!(*kept.borrow(), std::slice::from_ref(&work));
    local.update(cx, |p, cx| p.set_root(start.clone(), cx));
    cx.run_until_parked();
    click(cx, window, "files-favorites");
    click(cx, window, "files-favorite-0");
    assert_eq!(root_of(cx, &local), work);
    click(cx, window, "files-back");
    assert_eq!(root_of(cx, &local), start);
}

#[gpui_kit::test]
fn closing_the_list_with_a_button_gives_the_files_the_keyboard(cx: &mut TestAppContext) {
    let remote = remote();
    let panel = open_panel(cx, &remote, false);
    let _kept = keep_favorites(cx, &panel.panel);
    let window = panel.window;
    for button in ["files-favorite-star", "files-favorites"] {
        panel.row(cx, "/srv/notes.txt");
        click(cx, window, "files-favorites");
        click(cx, window, button);
        assert!(!shown(cx, window, "files-favorites-list"), "{button}");
        press(cx, window, "up");
        assert_ne!(panel.selected(cx), ["/srv/notes.txt"], "{button}");
    }
}

#[gpui_kit::test]
fn a_press_elsewhere_closes_the_list_and_keeps_its_own_focus(cx: &mut TestAppContext) {
    let remote = remote();
    init(cx);
    // Another panel and a text field beside the one with the list: what is
    // pressed there takes the keyboard. The terminal is in the app's tests.
    let mut panels = None;
    let sftp = remote.sftp.clone();
    let window = cx.open_window(
        size(px(700.), px(500.)),
        |window, cx: &mut Context<Root>| {
            let server = cx.new(|cx| {
                let mut panel = FilesPanel::new(sftp, "web-1", false, window, cx);
                panel.set_root(ROOT.into(), cx);
                panel
            });
            let other = server.update(cx, |p, cx| cx.new(|cx| p.computer(remote.dir.path(), cx)));
            let both = cx.new(|cx| Beside {
                panels: [server.clone(), other.clone()],
                field: cx.new(|cx| InputState::new(window, cx)),
            });
            panels = Some((server, other, both.clone()));
            Root::new(both, window, cx)
        },
    );
    let (server, other, both) = panels.unwrap();
    wait(cx, "the server", |cx| {
        !server.read_with(cx, |p, _| p.visible_names().is_empty())
    });
    let focused = |cx: &mut TestAppContext, handle: FocusHandle| {
        in_window(cx, window, |window, cx| {
            window.render_frame(cx);
            handle.contains_focused(window, cx)
        })
    };
    let field = both.read_with(cx, |both, cx| both.field.focus_handle(cx));
    for (target, takes) in [
        ("beside-field", field),
        (
            "beside-other",
            other.read_with(cx, |p, cx| p.focus_handle(cx)),
        ),
    ] {
        // Both panels have the arrow; the list is the server's.
        in_window(cx, window, |window, cx| {
            window.render_frame(cx);
            window.within("beside-server").click("files-favorites", cx);
        });
        cx.run_until_parked();
        assert!(shown(cx, window, "files-favorites-list"));
        click(cx, window, target);
        assert!(!shown(cx, window, "files-favorites-list"), "{target}");
        assert!(focused(cx, takes), "{target}");
    }
}

use gpui_kit::{
    FocusHandle, Focusable as _, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Styled as _,
    component::input::{Input, InputState},
    div,
    test::TestSupportExt as _,
};

struct Beside {
    panels: [Entity<FilesPanel>; 2],
    field: Entity<InputState>,
}

impl Render for Beside {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let [server, other] = self.panels.clone();
        div()
            .size_full()
            .flex()
            .child(
                div()
                    .id("beside-server")
                    .test_support()
                    .w(px(300.))
                    .h_full()
                    .child(server),
            )
            .child(
                div()
                    .id("beside-other")
                    .test_support()
                    .w(px(300.))
                    .h_full()
                    .child(other),
            )
            .child(
                div()
                    .id("beside-field")
                    .test_support()
                    .w(px(100.))
                    // The click goes to the middle: it has to hit the field.
                    .h(px(24.))
                    .child(Input::new(&self.field)),
            )
    }
}
