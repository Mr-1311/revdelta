//! Icons beyond the kit's default set, served next to it.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

pub use gpui_kit::assets::IconName as Icons;

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        ArrowDownToLine,
        ArrowUpFromLine,
        ChevronsDownUp,
        CloudDownload,
        CloudOff,
        CloudUpload,
        Columns2,
        FileArchive,
        FileBraces,
        FileCode,
        FileCog,
        FileImage,
        FileMusic,
        FileTerminal,
        FileType,
        FileVideoCamera,
        Files,
        FolderGit2,
        GitBranch,
        GitBranchPlus,
        GitCommitHorizontal,
        GitCommitVertical,
        GitCompare,
        Pencil,
        Regex,
        RotateCcw,
        Rows2,
        Save,
        SearchX,
        TextSearch,
        TextWrap,
        Trash,
        UnfoldVertical,
        WholeWord,
    ]
);

/// The kit's default icons plus `ExtraIcons`.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
