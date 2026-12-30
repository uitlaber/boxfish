//! The name and the picture Boxfish has in the notifications of the system.

use gpui_kit::App;
#[cfg(windows)]
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Windows shows it nowhere, but keeps the person's choices about the
/// notifications under it: it must stay the same.
const ID: &str = "Boxfish";

pub fn init(cx: &App) {
    cx.set_app_identity(ID, "Boxfish");
    #[cfg(windows)]
    if let Err(error) = icon() {
        eprintln!("notification icon: {error:#}");
    }
    #[cfg(windows)]
    if let Ok(dir) = boxfish_core::store::default_dir() {
        take_away(boxfish_agents::ActionNotices::tags(&dir));
    }
}

/// Windows takes the picture from a file named in the registry. The name is
/// written there by GPUI with the first notification.
#[cfg(windows)]
fn icon() -> anyhow::Result<()> {
    const LOGO: &[u8] = include_bytes!("../assets/logo/boxfish.png");
    let file = boxfish_core::store::default_dir()?.join("notification.png");
    if std::fs::read(&file).ok().as_deref() != Some(LOGO) {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&file, LOGO)?;
    }
    windows_registry::CURRENT_USER
        .create(format!(r"Software\Classes\AppUserModelId\{ID}"))?
        .set_string("IconUri", file.display().to_string())?;
    Ok(())
}

/// Takes away the notifications an earlier Boxfish left: a click on them tells
/// this one nothing, and GPUI takes away only what it showed itself.
///
/// Before the window, for a notification of this Boxfish may get the same tag.
/// On a thread of its own, for these calls wait for another process.
#[cfg(windows)]
fn take_away(tags: Vec<gpui_kit::SharedString>) {
    /// The system answers in milliseconds. If it is stuck, the window does not
    /// wait for it.
    const PATIENCE: std::time::Duration = std::time::Duration::from_millis(500);
    let (done, wait) = std::sync::mpsc::channel();
    // Once the window goes on, a tag may belong to a new notification.
    let late = Arc::new(AtomicBool::new(false));
    let given_up = late.clone();
    std::thread::spawn(move || {
        if let Err(error) = remove(ID, &tags, &given_up) {
            eprintln!("old notifications: {error}");
        }
        let _ = done.send(());
    });
    if wait.recv_timeout(PATIENCE).is_err() {
        late.store(true, Ordering::SeqCst);
    }
}

/// Windows lets no process remove one notification of an unpackaged program: the
/// history wants a group, and GPUI gives none. It does let one hide what it has
/// shown itself. So each of ours found there is shown again under its tag, which
/// replaces it, without a popup or a sound, and that one is hidden at once.
#[cfg(windows)]
fn remove(
    app: &str,
    tags: &[gpui_kit::SharedString],
    given_up: &AtomicBool,
) -> windows::core::Result<()> {
    use windows::{
        UI::Notifications::ToastNotificationManager, Win32::Foundation::ERROR_NOT_FOUND,
        core::HSTRING,
    };
    let app = HSTRING::from(app);
    let there = match ToastNotificationManager::History()?.GetHistoryWithId(&app) {
        Ok(there) => there,
        Err(error) if error.code() == ERROR_NOT_FOUND.to_hresult() => return Ok(()),
        Err(error) => return Err(error),
    };
    let there: Vec<String> = there
        .into_iter()
        .filter_map(|toast| Some(toast.Tag().ok()?.to_string()))
        .collect();
    let ours = held(tags, &there);
    if ours.is_empty() {
        return Ok(());
    }
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&app)?;
    for tag in ours {
        if given_up.load(Ordering::SeqCst) {
            break;
        }
        // The next one may go all the same.
        let taken = silent(&tag).and_then(|toast| {
            notifier.Show(&toast)?;
            notifier.Hide(&toast)
        });
        if let Err(error) = taken {
            eprintln!("old notification: {error}");
        }
    }
    Ok(())
}

/// Which of `tags` are among those the system holds, by its names for them.
#[cfg(windows)]
fn held(tags: &[gpui_kit::SharedString], there: &[String]) -> Vec<String> {
    let names = tags.iter().map(native);
    names.filter(|name| there.contains(name)).collect()
}

/// A notification nobody is to see. It expires soon, should hiding it fail.
#[cfg(windows)]
fn silent(tag: &str) -> windows::core::Result<windows::UI::Notifications::ToastNotification> {
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use windows::{
        Data::Xml::Dom::XmlDocument,
        Foundation::{DateTime, IReference, PropertyValue},
        UI::Notifications::ToastNotification,
        core::{HSTRING, Interface as _},
    };
    /// From 1601, where the time of Windows starts, to 1970.
    const EPOCH: Duration = Duration::from_secs(11_644_473_600);
    const LIFE: Duration = Duration::from_secs(5);
    let document = XmlDocument::new()?;
    document.LoadXml(&HSTRING::from(
        r#"<toast><visual><binding template="ToastGeneric"><text>Boxfish</text></binding></visual><audio silent="true"/></toast>"#,
    ))?;
    let toast = ToastNotification::CreateToastNotification(&document)?;
    toast.SetTag(&HSTRING::from(tag))?;
    toast.SetSuppressPopup(true)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let until = DateTime {
        // In steps of 100 nanoseconds.
        UniversalTime: ((EPOCH + now + LIFE).as_nanos() / 100) as i64,
    };
    let until = PropertyValue::CreateDateTime(until)?;
    toast.SetExpirationTime(&until.cast::<IReference<DateTime>>()?)?;
    Ok(toast)
}

/// The tag as GPUI gives it to Windows, see its `system_notifications.rs`.
#[cfg(windows)]
fn native(tag: &gpui_kit::SharedString) -> String {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let mut hasher = DefaultHasher::new();
    tag.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

#[cfg(all(test, windows))]
mod tests {
    use super::{ID, held, native, remove, silent};
    use boxfish_agents::ActionNotices;
    use std::{path::Path, sync::atomic::AtomicBool, time::Duration};

    #[test]
    fn each_tag_has_a_name_of_its_own() {
        let name = native(&"agent-acted-0".into());
        assert_eq!(name.len(), 16);
        assert_ne!(name, native(&"agent-acted-1".into()));
    }

    #[test]
    fn only_our_tags_that_the_system_holds_are_taken() {
        let ours = ActionNotices::tags(Path::new(r"C:\Data\One"));
        let other = ActionNotices::tags(Path::new(r"C:\Data\Two"));
        let there = [
            native(&ours[3]),
            native(&other[3]),
            native(&"agent-request".into()),
            native(&ours[0]),
        ];
        assert_eq!(held(&ours, &there), [native(&ours[0]), native(&ours[3])]);
        assert!(held(&ours, &[]).is_empty());
    }

    /// Against the notifications of this computer, under a name of its own:
    /// `cargo test -p boxfish taken_from_the_system -- --ignored`
    #[test]
    #[ignore = "shows silent notifications on this computer"]
    fn ours_are_taken_from_the_system() {
        use windows::{UI::Notifications::ToastNotificationManager, core::HSTRING};
        const APP: &str = "BoxfishTest.TakeAway";
        assert_ne!(APP, ID);
        let key = format!(r"Software\Classes\AppUserModelId\{APP}");
        windows_registry::CURRENT_USER
            .create(&key)
            .unwrap()
            .set_string("DisplayName", APP)
            .unwrap();
        let app = HSTRING::from(APP);
        let history = ToastNotificationManager::History().unwrap();
        let left = || -> Vec<String> {
            std::thread::sleep(Duration::from_secs(1));
            let there = history.GetHistoryWithId(&app).unwrap();
            let tags = there
                .into_iter()
                .map(|toast| toast.Tag().unwrap().to_string());
            let mut tags: Vec<String> = tags.collect();
            tags.sort();
            tags
        };
        let ours = ActionNotices::tags(Path::new(r"C:\Data\One"));
        let other = ActionNotices::tags(Path::new(r"C:\Data\Two"));
        let kept = [native(&other[0]), native(&"agent-request".into())];
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&app).unwrap();
        for tag in [native(&ours[0]), native(&ours[1])].iter().chain(&kept) {
            // These have to stay until they are looked at.
            let toast = silent(tag).unwrap();
            toast.SetExpirationTime(None).unwrap();
            notifier.Show(&toast).unwrap();
        }
        let before = left();
        let done = remove(APP, &ours, &AtomicBool::new(false));
        let after = left();
        history.ClearWithId(&app).unwrap();
        windows_registry::CURRENT_USER.remove_tree(&key).unwrap();
        assert_eq!(before.len(), 4, "{before:?}");
        done.unwrap();
        let mut kept = kept.to_vec();
        kept.sort();
        assert_eq!(after, kept);
    }
}
