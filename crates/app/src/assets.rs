use gpui_kit::{AssetSource, Result, SharedString, assets::icon_assets};
use std::borrow::Cow;

icon_assets!(
    Icons,
    [
        ArrowLeft,
        Bot,
        Check,
        CodeXml,
        Copy,
        Download,
        Folder,
        KeyRound,
        Key,
        Ellipsis,
        ClipboardPaste,
        LayoutGrid,
        Minus,
        Pencil,
        Plug,
        Plus,
        Rows3,
        Search,
        Server,
        Settings2,
        Terminal,
        Trash,
        Upload,
        X,
        FileInput,
        CircleAlert,
        CopyPlus,
        ChevronUp,
        ChevronDown,
        ArrowLeftRight,
        FileText,
        Columns2,
        Rows2,
        Undo2
    ]
);

macro_rules! os_icons {
    ($($name:literal),* $(,)?) => {
        fn os_icon(path: &str) -> Option<&'static [u8]> {
            match path {
                $(concat!("os/", $name, ".svg") =>
                    Some(include_bytes!(concat!("../assets/os/", $name, ".svg"))),)*
                _ => None,
            }
        }
    };
}

os_icons!(
    "almalinux",
    "alpinelinux",
    "archlinux",
    "centos",
    "debian",
    "fedora",
    "freebsd",
    "gentoo",
    "kalilinux",
    "linux",
    "linuxmint",
    "manjaro",
    "nixos",
    "opensuse",
    "openwrt",
    "proxmox",
    "raspberrypi",
    "redhat",
    "rockylinux",
    "synology",
    "ubuntu",
);

/// The Docker whale of the session header, painted in the colour of the text.
pub const WHALE: &str = "boxfish/docker-whale.svg";

/// The logo, and its drawing for sizes where the full one turns to mush.
pub const LOGO: &[u8] = include_bytes!("../assets/logo/boxfish.svg");
pub const LOGO_SMALL: &[u8] = include_bytes!("../assets/logo/boxfish-small.svg");

/// Boxfish's own images, then the icons its screens use, then those the
/// components draw themselves.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = os_icon(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if path == WHALE {
            let whale = include_bytes!("../assets/icons/docker-whale.svg");
            return Ok(Some(Cow::Borrowed(whale)));
        }
        if let Ok(Some(bytes)) = Icons.load(path) {
            return Ok(Some(bytes));
        }
        if let Some(bytes) = boxfish_agents::asset(path) {
            return Ok(Some(bytes));
        }
        if let Some(bytes) = boxfish_files::asset(path) {
            return Ok(Some(bytes));
        }
        if let Some(bytes) = boxfish_tools::asset(path) {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}
