//! Drive roots use the same internal paths as the local tree.
use super::*;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};

type Drive = (String, String);

pub(super) fn on_volume(path: &str) -> bool {
    if cfg!(windows) {
        path != "/"
    } else {
        path.starts_with("/Volumes/")
    }
}

fn current(drives: &[Drive], path: &str) -> Option<usize> {
    drives
        .iter()
        .enumerate()
        .filter(|(_, (_, root))| {
            if cfg!(windows) {
                path.get(..root.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(root))
                    && (path.len() == root.len() || path.as_bytes().get(root.len()) == Some(&b'/'))
            } else {
                paths::is_within(path, root)
            }
        })
        .max_by_key(|(_, (_, root))| root.len())
        .map(|(i, _)| i)
}

#[cfg(any(target_os = "macos", test))]
fn mac_drives(
    system: Option<String>,
    mounts: impl IntoIterator<Item = (String, bool)>,
) -> Vec<Drive> {
    let alias = system.as_deref().map(|name| join("/Volumes", name));
    let mut drives = vec![(
        system.unwrap_or_else(|| t!("Системный диск").into()),
        "/".into(),
    )];
    for (root, hidden) in mounts {
        if hidden || Some(&root) == alias.as_ref() || paths::parent(&root) != "/Volumes" {
            continue;
        }
        let name = file_name(&root);
        if name.is_empty() || name.starts_with('.') {
            continue;
        }
        drives.push((name.to_owned(), root));
    }
    drives[1..].sort_by_cached_key(|(name, _)| name.to_lowercase());
    drives
}

#[cfg(target_os = "macos")]
fn list() -> Vec<Drive> {
    // Read just the local symlink, never stat its neighbouring network mounts.
    let system = std::fs::read_dir("/Volumes")
        .into_iter()
        .flatten()
        .flatten()
        .find_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if name.starts_with('.') || !entry.file_type().ok()?.is_symlink() {
                return None;
            }
            (std::fs::read_link(entry.path()).ok()? == std::path::Path::new("/")).then_some(name)
        });
    // MNT_NOWAIT reads the kernel's cached mount table. Directory aliases
    // (including the system disk) and stale mount folders aren't mounts.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    let mut mounts = Vec::<libc::statfs>::with_capacity(count.max(0) as usize + 8);
    let bytes = mounts.capacity() * size_of::<libc::statfs>();
    // SAFETY: getfsstat initializes at most the supplied buffer in bytes.
    let read = unsafe { libc::getfsstat(mounts.as_mut_ptr(), bytes as i32, libc::MNT_NOWAIT) };
    unsafe {
        mounts.set_len((read.max(0) as usize).min(mounts.capacity()));
    }
    mac_drives(
        system,
        mounts.iter().filter_map(|m| {
            let bytes = m.f_mntonname.map(|b| b as u8);
            let path = std::ffi::CStr::from_bytes_until_nul(&bytes)
                .ok()?
                .to_str()
                .ok()?;
            Some((
                path.to_owned(),
                m.f_flags & libc::MNT_DONTBROWSE as u32 != 0,
            ))
        }),
    )
}

#[cfg(windows)]
fn list() -> Vec<Drive> {
    use windows_sys::Win32::{
        Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW},
        System::WindowsProgramming::DRIVE_FIXED,
    };
    local::list("/", true)
        .unwrap_or_default()
        .into_iter()
        .map(|entry| {
            let mut name = entry.name;
            let root: Vec<u16> = format!("{name}\\\0").encode_utf16().collect();
            let mut label = [0u16; 261];
            let null = std::ptr::null_mut();
            // Never probe optical, removable, remote or unavailable media for labels.
            // SAFETY: root is NUL terminated and label holds the specified capacity.
            if unsafe {
                GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED
                    && GetVolumeInformationW(
                        root.as_ptr(),
                        label.as_mut_ptr(),
                        label.len() as u32,
                        null,
                        null,
                        null,
                        std::ptr::null_mut(),
                        0,
                    ) != 0
            } && let Some(end) = label.iter().position(|c| *c == 0)
                && end > 0
            {
                name.push(' ');
                name.push_str(&String::from_utf16_lossy(&label[..end]));
            }
            (name, entry.path)
        })
        .collect()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn list() -> Vec<Drive> {
    vec![(t!("Системный диск").into(), "/".into())]
}

fn home(menu: PopupMenu, panel: WeakEntity<FilesPanel>) -> PopupMenu {
    menu.min_w(px(210.))
        .max_w(px(300.))
        .max_h(px(360.))
        .scrollable(true)
        .item(
            PopupMenuItem::new(t!("Домашняя папка")).on_click(move |_, _, cx| {
                let _ = panel.update(cx, |this, cx| this.go_home(cx));
            }),
        )
        .separator()
}

impl FilesPanel {
    pub(super) fn show_drives(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = cx.weak_entity();
        let path = self.root().to_owned();
        #[cfg(test)]
        let fake = self.test_drives.clone();
        let menu = PopupMenu::build(window, cx, |menu, window, cx| {
            let loading =
                home(menu.action_context(self.focus.clone()), panel.clone()).label(t!("Загрузка…"));
            let task = cx.background_spawn(async move {
                #[cfg(test)]
                if let Some(drives) = fake {
                    return drives;
                }
                list()
            });
            cx.spawn_in(window, async move |menu, cx| {
                let drives = task.await;
                let active = current(&drives, &path);
                let _ = menu.update_in(cx, |menu, window, cx| {
                    menu.rebuild(window, cx, |menu, _, _| {
                        let mut menu = home(menu, panel.clone());
                        for (i, (name, root)) in drives.into_iter().enumerate() {
                            let panel = panel.clone();
                            menu = menu.item(
                                PopupMenuItem::new(name)
                                    .checked(active == Some(i))
                                    .on_click(move |_, _, cx| {
                                        let _ = panel
                                            .update(cx, |this, cx| this.visit(root.clone(), cx));
                                    }),
                            );
                        }
                        menu
                    });
                });
            })
            .detach();
            loading
        });
        let closed = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.drive_menu = None;
            cx.notify();
        });
        window.focus(&menu.focus_handle(cx), cx);
        self.drive_menu = Some((menu, closed));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{current, mac_drives};

    #[test]
    fn drive_menu_omits_system_alias_and_hidden_mounts() {
        let drives = mac_drives(
            Some("Demo HD".into()),
            [
                ("/".into(), false),
                ("/Volumes/Demo HD".into(), false),
                ("/System/Volumes/Data".into(), false),
                ("/Volumes/.private".into(), false),
                ("/Volumes/Support".into(), true),
                ("/Volumes/Archive".into(), false),
                ("/Volumes/Archive/nested".into(), false),
                ("/Volumes/Studio".into(), false),
            ],
        );
        assert_eq!(
            drives,
            [
                ("Demo HD".into(), "/".into()),
                ("Archive".into(), "/Volumes/Archive".into()),
                ("Studio".into(), "/Volumes/Studio".into()),
            ]
        );
        #[cfg(windows)]
        {
            let drives = [
                ("C: Demo".into(), "/C:".into()),
                ("D:".into(), "/D:".into()),
            ];
            assert_eq!(current(&drives, "/d:/work"), Some(1));
            assert_eq!(current(&drives, "/"), None);
        }
        #[cfg(not(windows))]
        {
            assert_eq!(current(&drives, "/Users/demo"), Some(0));
            assert_eq!(current(&drives, "/Volumes/Archive/movie"), Some(1));
            assert_eq!(current(&drives, "/Volumes/Studio"), Some(2));
            assert_eq!(current(&drives, "/Volumes/Archive2"), Some(0));
        }
    }
}
