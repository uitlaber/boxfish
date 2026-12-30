//! Boxfish's remote files: a tree like the one in VS Code, transfers, and a
//! text editor that saves back over SFTP.
//!
//! Call [`init`] once after `gpui_kit::init`, serve [`asset`] from the
//! application's `AssetSource`, and give the views a window whose root is
//! `gpui_kit::base::Root`: questions are asked in its dialogs.

#[macro_use]
extern crate boxfish_lang;

extern crate gpui_kit as gpui;

/// A shortcut with Cmd on macOS and Ctrl elsewhere.
macro_rules! primary {
    ($key:literal) => {
        if cfg!(target_os = "macos") {
            concat!("cmd-", $key)
        } else {
            concat!("ctrl-", $key)
        }
    };
}

/// The name of such a shortcut on the screen, with text around it.
macro_rules! primary_label {
    ($before:literal, $key:literal, $after:literal) => {
        if cfg!(target_os = "macos") {
            concat!($before, "Cmd+", $key, $after)
        } else {
            concat!($before, "Ctrl+", $key, $after)
        }
    };
}

mod dialogs;
mod diff;
mod editor;
mod external;
mod icons;
mod panel;
pub mod paths;
mod remote;
mod text;
mod transfers;
mod tree;
mod version_view;

pub use editor::{CloseFile, EDITOR_LIMIT, EditorEvent, EditorStatus, RemoteEditor, SaveFile};
pub use external::{ExternalEditor, Launcher, installed_editors, launch_editor};
pub use icons::{Assets, asset, icon_path};
pub use panel::{
    AddFavorite, ChooseEditor, CollapseOrParent, CopyPath, Delete, Download, EnterFolder,
    ExpandOrChild, ExtendDown, ExtendUp, FilesEvent, FilesPanel, FollowLog, GoBack, GoHome, GoUp,
    MAX_WIDTH, MIN_WIDTH, NewFile, NewFolder, Open, OpenInEditor, OpenInTerminal, PageDown, PageUp,
    Permissions, Refresh, RemoveFavorite, Rename, SelectAll, SelectDown, SelectFirst, SelectLast,
    SelectUp, ShowVersions, UploadHere,
};
pub use paths::{cd_command, shell_quote};
pub use transfers::{TransferInfo, TransferKind, TransferState};

/// Registers the key bindings of the panel and the editor.
pub fn init(cx: &mut gpui_kit::App) {
    panel::bind_keys(cx);
    editor::bind_keys(cx);
}

#[cfg(test)]
mod real_sshd_tests;
#[cfg(test)]
mod tests;
