//! Coloured file type icons (Material Icon Theme) and the assets the panel and
//! the editor need. Draw the coloured ones with `img()`: `svg()` paints a
//! single colour.

use gpui_kit::{AssetSource, Result, SharedString, assets::icon_assets};
use std::borrow::Cow;

icon_assets!(
    Lucide,
    [
        ArrowLeft,
        ArrowUp,
        ChevronDown,
        ChevronRight,
        CopyMinus,
        Download,
        Eye,
        EyeOff,
        FilePlus,
        FolderPlus,
        HardDrive,
        House,
        Lock,
        Monitor,
        Search,
        Server,
        Star,
        StarFill,
        RefreshCw,
        Save,
        TriangleAlert,
        RotateCcwClock,
        Unplug,
        Upload,
        X
    ]
);

macro_rules! file_icons {
    ($($name:literal),* $(,)?) => {
        #[cfg(test)]
        const NAMES: &[&str] = &[$($name),*];

        fn file_icon(name: &str) -> Option<&'static [u8]> {
            match name {
                $($name => Some(include_bytes!(concat!("../assets/icons/", $name, ".svg"))),)*
                _ => None,
            }
        }
    };
}

file_icons!(
    "certificate",
    "console",
    "css",
    "database",
    "docker",
    "document",
    "folder",
    "folder-config",
    "folder-config-open",
    "folder-css",
    "folder-css-open",
    "folder-database",
    "folder-database-open",
    "folder-docker",
    "folder-docker-open",
    "folder-git",
    "folder-git-open",
    "folder-images",
    "folder-images-open",
    "folder-log",
    "folder-log-open",
    "folder-node",
    "folder-node-open",
    "folder-open",
    "folder-public",
    "folder-public-open",
    "folder-scripts",
    "folder-scripts-open",
    "folder-src",
    "folder-src-open",
    "folder-test",
    "folder-test-open",
    "git",
    "html",
    "image",
    "javascript",
    "json",
    "log",
    "nginx",
    "nodejs",
    "react",
    "readme",
    "settings",
    "tune",
    "typescript",
    "yaml",
    "zip",
);

const PREFIX: &str = "files/icons/";

/// Bytes of an asset used by this crate, for the application's `AssetSource`.
/// Returns `None` for paths it does not own.
pub fn asset(path: &str) -> Option<Cow<'static, [u8]>> {
    if let Some(name) = path.strip_prefix(PREFIX) {
        return file_icon(name.strip_suffix(".svg")?).map(Cow::Borrowed);
    }
    Lucide.load(path).ok().flatten()
}

/// The crate's assets plus GPUI Kit's own, for a program that has no other.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match asset(path) {
            Some(bytes) => Ok(Some(bytes)),
            None => gpui_kit::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

fn file_kind(name: &str) -> &'static str {
    let lower = name.to_lowercase();
    match lower.as_str() {
        "dockerfile" | ".dockerignore" | "compose.yml" | "compose.yaml" => return "docker",
        "docker-compose.yml" | "docker-compose.yaml" => return "docker",
        "package.json" | "package-lock.json" => return "nodejs",
        "nginx.conf" => return "nginx",
        ".gitignore" | ".gitattributes" | ".gitmodules" => return "git",
        _ if lower.starts_with("dockerfile.") => return "docker",
        _ if lower.starts_with("readme") => return "readme",
        _ if lower == ".env" || lower.starts_with(".env.") => return "tune",
        _ => {}
    }
    match lower.rsplit_once('.').map_or("", |(_, ext)| ext) {
        "ts" | "mts" | "cts" => "typescript",
        "js" | "mjs" | "cjs" => "javascript",
        "tsx" | "jsx" => "react",
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "bat" | "cmd" => "console",
        "sql" | "db" | "sqlite" | "sqlite3" => "database",
        "gz" | "zip" | "tar" | "tgz" | "xz" | "bz2" | "zst" | "7z" | "rar" => "zip",
        "css" | "scss" | "sass" | "less" => "css",
        "html" | "htm" => "html",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "ico" | "bmp" | "avif" => "image",
        "log" => "log",
        "json" | "jsonc" => "json",
        "yml" | "yaml" => "yaml",
        "pem" | "crt" | "cer" | "key" | "pub" | "p12" | "pfx" => "certificate",
        "conf" | "cfg" | "ini" | "toml" | "service" | "properties" => "settings",
        "env" => "tune",
        _ => "document",
    }
}

fn folder_kind(name: &str) -> &'static str {
    match name.to_lowercase().as_str() {
        "config" | "configs" | "conf" | "conf.d" | "etc" | ".config" => "folder-config",
        "logs" | "log" => "folder-log",
        "public" | "www" | "public_html" => "folder-public",
        "src" => "folder-src",
        "node_modules" => "folder-node",
        ".git" | ".github" => "folder-git",
        "images" | "img" => "folder-images",
        "scripts" | "bin" => "folder-scripts",
        "db" | "database" | "migrations" => "folder-database",
        "styles" | "css" => "folder-css",
        "test" | "tests" => "folder-test",
        "docker" => "folder-docker",
        _ => "folder",
    }
}

/// The asset path of the icon for an item called `name`.
pub fn icon_path(name: &str, is_dir: bool, open: bool) -> String {
    if !is_dir {
        return format!("{PREFIX}{}.svg", file_kind(name));
    }
    let open = if open { "-open" } else { "" };
    format!("{PREFIX}{}{open}.svg", folder_kind(name))
}

#[cfg(test)]
fn icon_names() -> &'static [&'static str] {
    NAMES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_path_resolves() {
        for name in [
            "a.ts",
            "a.tsx",
            "a.js",
            "x.sh",
            "x.sql",
            "x.tar.gz",
            "x.css",
            "x.html",
            "x.png",
            "x.log",
            "x.json",
            "x.yml",
            "x.pem",
            "x.conf",
            ".env",
            ".gitignore",
            "Dockerfile",
            "docker-compose.yml",
            "package.json",
            "README.md",
            "nginx.conf",
            "unknown",
        ] {
            assert!(asset(&icon_path(name, false, false)).is_some(), "{name}");
        }
        for name in [
            "config",
            "logs",
            "public",
            "src",
            "node_modules",
            ".git",
            "images",
            "scripts",
            "db",
            "styles",
            "tests",
            "docker",
            "other",
        ] {
            assert!(asset(&icon_path(name, true, false)).is_some(), "{name}");
            assert!(asset(&icon_path(name, true, true)).is_some(), "{name} open");
        }
        assert!(asset("icons/upload.svg").is_some());
        assert!(asset("icons/rotate-ccw-clock.svg").is_some());
        assert!(asset("files/icons/nope.svg").is_none());
        assert_eq!(
            icon_path("docker-compose.yml", false, false),
            "files/icons/docker.svg"
        );
        assert_eq!(
            icon_path("src", true, true),
            "files/icons/folder-src-open.svg"
        );
        assert!(icon_names().iter().all(|n| file_icon(n).is_some()));
    }
}
