//! The icons the views need beyond GPUI Kit's own small set.

use gpui_kit::{AssetSource, Result, SharedString, assets::icon_assets};
use std::borrow::Cow;

icon_assets!(Lucide, [Copy, Pencil, Play, Plus, Search, TriangleAlert, X]);

/// Bytes of an icon used by this crate, for the application's `AssetSource`.
/// Returns `None` for paths it does not own.
pub fn asset(path: &str) -> Option<Cow<'static, [u8]>> {
    Lucide.load(path).ok().flatten()
}

/// The crate's icons plus GPUI Kit's own, for a program that has no other.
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
