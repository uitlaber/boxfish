//! Everything Boxfish keeps on disk, as readable JSON.

use crate::model::{Host, Snippet, Tunnel, new_id};
use crate::theme::{DEFAULT_LIGHT_THEME, DEFAULT_THEME, Theme, built_in};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub const FONT_SIZES: std::ops::RangeInclusive<u8> = 10..=20;
/// The panel beside a terminal, until the person drags it.
pub const SIDE_WIDTH: u16 = 310;
/// The settings of a host beside the list, until the person drags them.
pub const DETAILS_WIDTH: u16 = 300;

/// How many lines of output a terminal may keep.
pub const SCROLLBACK: [u32; 4] = [1_000, 10_000, 50_000, 100_000];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cursor {
    #[default]
    Block,
    Beam,
    Underline,
    /// A value of a newer version.
    #[serde(other)]
    Unknown,
}

/// A key combination of a command, as `ctrl-shift-k`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Shortcut {
    pub keys: String,
    /// In a terminal the keys go to the server instead.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outside_terminal: bool,
}

/// What the right mouse button does in a terminal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RightClick {
    /// Copies the selection, pastes when there is none.
    #[default]
    Paste,
    Menu,
    #[serde(other)]
    Unknown,
}

/// What the files of a server are sorted by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortBy {
    Modified,
    Size,
    #[default]
    #[serde(other)]
    Name,
}

/// The order of the files of a server. Folders always come first.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilesSort {
    pub by: SortBy,
    pub descending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The code of the language; empty means the language of the system.
    /// Settings written before there was a choice stay Russian.
    #[serde(default = "russian")]
    pub language: String,
    pub theme: String,
    /// Follow the light or dark mode of the system.
    pub follow_system: bool,
    pub light_theme: String,
    pub dark_theme: String,
    pub terminal_font_size: u8,
    /// Font of the terminal; empty means the best one installed.
    pub terminal_font: String,
    pub cursor: Cursor,
    pub cursor_blink: bool,
    /// Lines of output a terminal keeps.
    pub scrollback: u32,
    pub copy_on_select: bool,
    pub right_click: RightClick,
    /// Connect again by itself when the connection is lost.
    pub reconnect: bool,
    /// Show how busy the server is under its terminal.
    pub server_stats: bool,
    /// A notification of the system when a long command ends while the window
    /// is not in use.
    pub command_notifications: bool,
    /// The program files of a server are opened in; empty means the first
    /// editor found.
    pub external_editor: String,
    /// Keep what a file on a server held before it was changed, for a month.
    pub file_versions: bool,
    /// Keep what agents got back, encrypted, for a month.
    pub agent_replies: bool,
    /// Tell through the system that an agent waits for an answer.
    pub agent_notifications: bool,
    /// Tell through the system what an agent did without asking.
    pub agent_action_notifications: bool,
    /// On Windows: the close button hides the window and Boxfish stays by the
    /// clock. Other systems keep the value and do nothing with it.
    #[serde(skip_serializing_if = "is_true")]
    pub keep_running: bool,
    /// The person was told that closing the window is not leaving.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub told_it_stays: bool,
    /// On macOS: Touch ID, Apple Watch or the password of the Mac before
    /// actions on production hosts. Other systems keep the value and do
    /// nothing with it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub confirm_person: bool,
    /// Shortcuts the person changed, by command. An empty list switches the
    /// command's shortcut off; a missing command has its usual one.
    pub shortcuts: BTreeMap<String, Vec<Shortcut>>,
    pub host_cards: bool,
    pub files_sort: FilesSort,
    /// Folders of this computer the person marked, in the order of adding.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub local_favorite_folders: Vec<String>,
    /// Width of the panel beside a terminal, in pixels.
    pub side_width: u16,
    /// Width of the host settings beside the list, in pixels.
    pub details_width: u16,
}

fn is_true(on: &bool) -> bool {
    *on
}

fn russian() -> String {
    "ru".into()
}

/// The language of the settings in `dir`, without opening the data: another
/// Boxfish may hold it. Empty, the language of the system, when unreadable.
pub fn language_in(dir: &Path) -> String {
    std::fs::read(dir.join("settings.json"))
        .ok()
        .and_then(|text| serde_json::from_slice::<Settings>(&text).ok())
        .map(|settings| settings.language)
        .unwrap_or_default()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: String::new(),
            theme: DEFAULT_THEME.into(),
            follow_system: false,
            light_theme: DEFAULT_LIGHT_THEME.into(),
            dark_theme: DEFAULT_THEME.into(),
            terminal_font_size: 13,
            terminal_font: String::new(),
            cursor: Cursor::Block,
            cursor_blink: false,
            scrollback: 10_000,
            copy_on_select: false,
            right_click: RightClick::Paste,
            reconnect: true,
            server_stats: true,
            command_notifications: true,
            external_editor: String::new(),
            file_versions: true,
            agent_replies: true,
            agent_notifications: true,
            agent_action_notifications: true,
            keep_running: true,
            told_it_stays: false,
            confirm_person: false,
            shortcuts: BTreeMap::new(),
            host_cards: false,
            files_sort: FilesSort::default(),
            local_favorite_folders: Vec::new(),
            side_width: SIDE_WIDTH,
            details_width: DETAILS_WIDTH,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct HostsFile {
    hosts: Vec<Host>,
    shared_snippets: Vec<Snippet>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct TunnelsFile {
    tunnels: Vec<Tunnel>,
}

pub struct Store {
    dir: PathBuf,
    pub hosts: Vec<Host>,
    /// Snippets offered on every host.
    pub shared_snippets: Vec<Snippet>,
    pub settings: Settings,
    pub tunnels: Vec<Tunnel>,
    user_themes: Vec<Theme>,
}

/// `%APPDATA%\Boxfish`, on macOS `~/Library/Application Support/Boxfish`, or
/// `BOXFISH_DATA_DIR` when it is set.
pub fn default_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("BOXFISH_DATA_DIR").filter(|dir| !dir.is_empty()) {
        return Ok(dir.into());
    }
    usual_dir()
}

/// The data folder of somebody who chose no other.
pub(crate) fn usual_dir() -> Result<PathBuf> {
    let base = if cfg!(target_os = "macos") {
        std::env::home_dir()
            .filter(|home| home.is_absolute())
            .map(|home| home.join("Library/Application Support"))
    } else {
        std::env::var_os("APPDATA").map(PathBuf::from)
    };
    let base = base.context(t!("не найдена папка данных приложений"))?;
    Ok(base.join("Boxfish"))
}

impl Store {
    /// Loads the data. A file that cannot be read is moved aside, never
    /// overwritten; the second value lists such files for the user.
    pub fn open(dir: impl Into<PathBuf>) -> Result<(Self, Vec<PathBuf>)> {
        let dir = dir.into();
        fs::create_dir_all(&dir)
            .with_context(|| t!("не удалось создать папку {}", dir.display()))?;
        let mut damaged = Vec::new();
        let hosts: HostsFile = load(&dir.join("hosts.json"), &mut damaged)?;
        let mut settings: Settings = load(&dir.join("settings.json"), &mut damaged)?;
        settings.terminal_font_size = settings
            .terminal_font_size
            .clamp(*FONT_SIZES.start(), *FONT_SIZES.end());
        if !SCROLLBACK.contains(&settings.scrollback) {
            settings.scrollback = Settings::default().scrollback;
        }
        let user_themes = load(&dir.join("themes.json"), &mut damaged)?;
        let tunnels: TunnelsFile = load(&dir.join("tunnels.json"), &mut damaged)?;
        let store = Self {
            dir,
            hosts: hosts.hosts,
            shared_snippets: hosts.shared_snippets,
            settings,
            tunnels: tunnels.tunnels,
            user_themes,
        };
        Ok((store, damaged))
    }

    /// The folder with the data.
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    pub fn save_hosts(&self) -> Result<()> {
        save(
            &self.dir.join("hosts.json"),
            &HostsFile {
                hosts: self.hosts.clone(),
                shared_snippets: self.shared_snippets.clone(),
            },
        )
    }

    pub fn save_tunnels(&self) -> Result<()> {
        save(
            &self.dir.join("tunnels.json"),
            &TunnelsFile {
                tunnels: self.tunnels.clone(),
            },
        )
    }

    /// Removes a host together with its tunnels and saves both files.
    pub fn remove_host(&mut self, id: &str) -> Result<()> {
        self.hosts.retain(|host| host.id != id);
        self.tunnels.retain(|tunnel| tunnel.host_id != id);
        self.save_hosts()?;
        self.save_tunnels()
    }

    pub fn save_settings(&self) -> Result<()> {
        save(&self.dir.join("settings.json"), &self.settings)
    }

    fn save_themes(&self) -> Result<()> {
        save(&self.dir.join("themes.json"), &self.user_themes)
    }

    pub fn host(&self, id: &str) -> Option<&Host> {
        self.hosts.iter().find(|host| host.id == id)
    }

    pub fn host_mut(&mut self, id: &str) -> Option<&mut Host> {
        self.hosts.iter_mut().find(|host| host.id == id)
    }

    /// Host groups in display order: named ones as they were created, then
    /// the hosts without a group.
    pub fn grouped<'a>(&'a self, query: &str) -> Vec<(&'a str, Vec<&'a Host>)> {
        let mut groups: Vec<(&str, Vec<&Host>)> = Vec::new();
        for host in self.hosts.iter().filter(|host| host.matches(query)) {
            match groups.iter_mut().find(|(name, _)| *name == host.group) {
                Some((_, hosts)) => hosts.push(host),
                None => groups.push((&host.group, vec![host])),
            }
        }
        groups.sort_by_key(|(name, _)| name.is_empty());
        groups
    }

    /// Adds hosts whose target is not in the list yet; returns how many.
    pub fn add_new_hosts(&mut self, hosts: Vec<Host>) -> Result<usize> {
        let before = self.hosts.len();
        for host in hosts {
            let known = |h: &Host| {
                h.address.eq_ignore_ascii_case(&host.address)
                    && h.port == host.port
                    && h.user == host.user
            };
            if !self.hosts.iter().any(known) {
                self.hosts.push(host);
            }
        }
        if self.hosts.len() != before {
            self.save_hosts()?;
        }
        Ok(self.hosts.len() - before)
    }

    pub fn themes(&self) -> Vec<Theme> {
        let mut themes = built_in();
        themes.extend(self.user_themes.iter().cloned());
        themes
    }

    pub fn is_user_theme(&self, id: &str) -> bool {
        self.user_themes.iter().any(|theme| theme.id == id)
    }

    /// The theme to show, falling back to the default when it was deleted.
    pub fn active_theme(&self, system_is_dark: bool) -> Theme {
        let id = match (self.settings.follow_system, system_is_dark) {
            (false, _) => &self.settings.theme,
            (true, true) => &self.settings.dark_theme,
            (true, false) => &self.settings.light_theme,
        };
        let themes = self.themes();
        let found = themes.iter().find(|theme| theme.id == *id);
        found.unwrap_or(&themes[0]).clone()
    }

    /// Selects a theme; with "follow Windows" on it becomes the light or the
    /// dark one by its own background.
    pub fn select_theme(&mut self, theme: &Theme) -> Result<()> {
        if self.settings.follow_system {
            if theme.colors.background.is_dark() {
                self.settings.dark_theme = theme.id.clone();
            } else {
                self.settings.light_theme = theme.id.clone();
            }
        }
        self.settings.theme = theme.id.clone();
        self.save_settings()
    }

    /// Adds a theme, or replaces the user theme with the same id. The name is
    /// made unique.
    pub fn put_theme(&mut self, mut theme: Theme) -> Result<Theme> {
        if built_in().iter().any(|b| b.id == theme.id) {
            theme.id = new_id();
        }
        let base = theme.name.clone();
        let mut number = 2;
        while self
            .themes()
            .iter()
            .any(|other| other.id != theme.id && other.name == theme.name)
        {
            theme.name = format!("{base} {number}");
            number += 1;
        }
        match self.user_themes.iter_mut().find(|t| t.id == theme.id) {
            Some(slot) => *slot = theme.clone(),
            None => self.user_themes.push(theme.clone()),
        }
        self.save_themes()?;
        Ok(theme)
    }

    pub fn delete_theme(&mut self, id: &str) -> Result<()> {
        self.user_themes.retain(|theme| theme.id != id);
        self.save_themes()
    }
}

fn load<T: DeserializeOwned + Default>(path: &Path, damaged: &mut Vec<PathBuf>) -> Result<T> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        // Not damaged, only unavailable: starting empty would lose the data
        // at the next save.
        Err(error) => {
            return Err(error).with_context(|| t!("не удалось прочитать {}", path.display()));
        }
    };
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    match serde_json::from_slice(text) {
        Ok(value) => Ok(value),
        Err(_) => {
            let aside = path.with_extension(format!("damaged-{}.json", new_id()));
            fs::rename(path, &aside)
                .with_context(|| t!("не удалось отложить {}", path.display()))?;
            damaged.push(aside);
            Ok(T::default())
        }
    }
}

/// Writes a neighbour file and renames it over the old one, so a crash leaves
/// either the old data or the new.
pub(crate) fn save<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let write = || -> Result<()> {
        let temp = path.with_extension("json.tmp");
        let mut file = fs::File::create(&temp)?;
        file.write_all(&serde_json::to_vec_pretty(value)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        Ok(())
    };
    write().with_context(|| t!("не удалось сохранить {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(dir: &Path) -> Store {
        let (store, damaged) = Store::open(dir).unwrap();
        assert!(damaged.is_empty());
        store
    }

    #[test]
    fn the_language_is_read_without_opening_the_data() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(language_in(dir.path()), "");
        fs::write(dir.path().join("settings.json"), r#"{"language": "en"}"#).unwrap();
        assert_eq!(language_in(dir.path()), "en");
        // Settings from before there was a choice.
        fs::write(dir.path().join("settings.json"), "{}").unwrap();
        assert_eq!(language_in(dir.path()), "ru");
        fs::write(dir.path().join("settings.json"), "{oops").unwrap();
        assert_eq!(language_in(dir.path()), "");
    }

    #[test]
    fn terminal_settings_and_shortcuts_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(dir.path());
        let shortcut = Shortcut {
            keys: "ctrl-j".into(),
            outside_terminal: false,
        };
        store.settings.cursor = Cursor::Beam;
        store.settings.right_click = RightClick::Menu;
        store.settings.scrollback = 50_000;
        store
            .settings
            .shortcuts
            .insert("quick_open".into(), vec![shortcut]);
        store.settings.shortcuts.insert("find".into(), Vec::new());
        store.save_settings().unwrap();
        assert_eq!(open(dir.path()).settings, store.settings);

        // Settings of an older version, and values of a newer one.
        let file = dir.path().join("settings.json");
        fs::write(&file, r#"{"theme": "nord"}"#).unwrap();
        let old = open(dir.path()).settings;
        assert_eq!((old.scrollback, old.cursor), (10_000, Cursor::Block));
        assert!(old.shortcuts.is_empty());
        assert_eq!(
            (old.language, Settings::default().language),
            ("ru".into(), String::new())
        );
        fs::write(&file, r#"{"cursor": "star", "scrollback": 7}"#).unwrap();
        let new = open(dir.path()).settings;
        assert_eq!((new.scrollback, new.cursor), (10_000, Cursor::Unknown));
    }

    #[test]
    fn file_versions_are_on_unless_chosen_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        let kept = || open(dir.path()).settings.file_versions;
        assert!(kept());
        let file = dir.path().join("settings.json");
        for chosen in [true, false] {
            fs::write(&file, format!(r#"{{"file_versions": {chosen}}}"#)).unwrap();
            assert_eq!(kept(), chosen);
        }
    }

    #[test]
    fn actions_without_a_question_are_told_about_until_switched_off() {
        let dir = tempfile::tempdir().unwrap();
        // Settings written before there was such a choice.
        let old = r#"{"language": "ru", "agent_notifications": false}"#;
        fs::write(dir.path().join("settings.json"), old).unwrap();
        let mut store = open(dir.path());
        assert!(store.settings.agent_action_notifications);
        assert!(!store.settings.agent_notifications);
        store.settings.agent_action_notifications = false;
        store.save_settings().unwrap();
        assert!(!open(dir.path()).settings.agent_action_notifications);
    }

    #[test]
    fn the_word_about_a_hidden_window_is_kept_only_once_said() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(dir.path());
        store.save_settings().unwrap();
        // Other systems never say it, and their file stays as it was.
        let file = fs::read_to_string(dir.path().join("settings.json")).unwrap();
        assert!(!file.contains("told_it_stays"));
        store.settings.told_it_stays = true;
        store.save_settings().unwrap();
        assert!(open(dir.path()).settings.told_it_stays);
    }

    #[test]
    fn keeping_on_after_the_window_is_closed_is_on_until_switched_off() {
        let dir = tempfile::tempdir().unwrap();
        // Settings written before there was such a choice.
        fs::write(dir.path().join("settings.json"), r#"{"language": "ru"}"#).unwrap();
        let mut store = open(dir.path());
        assert!(store.settings.keep_running);
        store.save_settings().unwrap();
        let file = fs::read_to_string(dir.path().join("settings.json")).unwrap();
        assert!(!file.contains("keep_running"));
        store.settings.keep_running = false;
        store.save_settings().unwrap();
        assert!(!open(dir.path()).settings.keep_running);
    }

    #[test]
    fn confirming_the_person_is_off_until_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(dir.path());
        assert!(!store.settings.confirm_person);
        store.save_settings().unwrap();
        let file = fs::read_to_string(dir.path().join("settings.json")).unwrap();
        assert!(!file.contains("confirm_person"));
        store.settings.confirm_person = true;
        store.save_settings().unwrap();
        assert!(open(dir.path()).settings.confirm_person);
    }

    #[test]
    fn data_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(dir.path());
        assert_eq!(store.active_theme(true).name, "Dracula");
        let mut host = Host::new("Магазин", "shop.example");
        host.group = "Работа".into();
        store.hosts.push(host);
        store.save_hosts().unwrap();
        store.settings.host_cards = true;
        store.save_settings().unwrap();
        let theme = store.put_theme(built_in().remove(0)).unwrap();
        store.select_theme(&theme).unwrap();

        let again = open(dir.path());
        assert_eq!(again.hosts, store.hosts);
        assert_eq!(again.settings, store.settings);
        assert_eq!(again.active_theme(true), theme);
        assert_eq!(theme.name, "Dracula 2");
    }

    #[test]
    fn tunnels_are_stored_and_leave_with_their_host() {
        let dir = tempfile::tempdir().unwrap();
        // Data written before tunnels existed still opens.
        fs::write(
            dir.path().join("hosts.json"),
            r#"{"hosts":[{"id":"h","name":"a","address":"a"}]}"#,
        )
        .unwrap();
        let mut store = open(dir.path());
        assert!(store.tunnels.is_empty());
        store.tunnels.push(Tunnel {
            id: new_id(),
            name: "База".into(),
            host_id: "h".into(),
            local_port: 5433,
            remote_host: "localhost".into(),
            remote_port: 5432,
            autostart: true,
        });
        store.save_tunnels().unwrap();
        let mut again = open(dir.path());
        assert_eq!(again.tunnels, store.tunnels);
        again.remove_host("h").unwrap();
        let after = open(dir.path());
        assert!(after.hosts.is_empty() && after.tunnels.is_empty());
    }

    #[test]
    fn a_damaged_file_is_kept_aside() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("hosts.json"), "{oops").unwrap();
        let (store, damaged) = Store::open(dir.path()).unwrap();
        assert!(store.hosts.is_empty());
        store.save_hosts().unwrap();
        assert_eq!(damaged.len(), 1);
        assert_eq!(fs::read_to_string(&damaged[0]).unwrap(), "{oops");
    }

    #[test]
    fn built_in_themes_cannot_be_replaced_and_deleting_falls_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(dir.path());
        let count = store.themes().len();
        let mut theme = built_in().remove(4);
        theme.name = "Моя".into();
        let mine = store.put_theme(theme).unwrap();
        assert_ne!(mine.id, "nord");
        store.put_theme(mine.clone()).unwrap();
        assert_eq!(store.themes().len(), count + 1);
        store.select_theme(&mine).unwrap();
        store.delete_theme(&mine.id).unwrap();
        assert_eq!(store.active_theme(true).id, DEFAULT_THEME);
        store.delete_theme("nord").unwrap();
        assert_eq!(store.themes().len(), count);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_data_lives_where_macos_keeps_it() {
        // The tests set no `BOXFISH_DATA_DIR`; a person running them may.
        if std::env::var_os("BOXFISH_DATA_DIR").is_none() {
            let dir = default_dir().unwrap();
            assert!(dir.is_absolute());
            assert!(dir.ends_with("Library/Application Support/Boxfish"));
        }
    }

    #[test]
    fn following_windows_picks_by_mode() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(dir.path());
        store.settings.follow_system = true;
        let themes = built_in();
        store.select_theme(&themes[4]).unwrap();
        store.select_theme(&themes[5]).unwrap();
        assert_eq!(store.active_theme(true).id, "nord");
        assert_eq!(store.active_theme(false).id, "solarized-light");
    }

    #[test]
    fn grouping_and_import_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(dir.path());
        let mut a = Host::new("a", "a.example");
        let b = Host::new("b", "b.example");
        a.group = "Работа".into();
        assert_eq!(store.add_new_hosts(vec![b.clone(), a.clone()]).unwrap(), 2);
        assert_eq!(store.add_new_hosts(vec![a, b]).unwrap(), 0);
        let names: Vec<_> = store
            .grouped("")
            .iter()
            .map(|g| (g.0.to_string(), g.1.len()))
            .collect();
        assert_eq!(names, [("Работа".to_string(), 1), (String::new(), 1)]);
        assert_eq!(store.grouped("b.ex").len(), 1);
    }
}
