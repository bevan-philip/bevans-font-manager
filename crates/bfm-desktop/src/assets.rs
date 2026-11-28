//! The app's assets: gpui-kit's default icon bundle plus the Lucide icons the
//! app uses that the default bundle leaves out. An icon missing from both
//! renders as an empty square, so every icon the view names belongs in
//! `default-icons.txt` of gpui-kit-assets or in the list below.

use std::borrow::Cow;

use gpui_kit::assets::{Assets, icon_assets};
use gpui_kit::{AssetSource, Result, SharedString};

icon_assets!(
    ExtraIcons,
    [
        ArchiveRestore,
        CheckCheck,
        Database,
        DatabaseBackup,
        Download,
        FilePlus,
        FolderPlus,
        Library,
        ListFilter,
        Monitor,
        SearchX,
        Trash,
        Type,
        Upload,
    ]
);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match ExtraIcons.load(path)? {
            Some(bytes) => Ok(Some(bytes)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
