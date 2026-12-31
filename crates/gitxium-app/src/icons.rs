//! Icon sources: the component defaults plus the Git icons we use, so the binary stays small.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString, assets::Assets};

pub use gpui_kit::assets::IconName;

gpui_kit::assets::icon_assets!(
    GitIcons,
    [
        AppWindow,
        Archive,
        ArchiveRestore,
        ArrowDownUp,
        ArrowDownToLine,
        ArrowUpToLine,
        BookOpen,
        Bug,
        Cherry,
        ClipboardList,
        Clock,
        CloudDownload,
        CodeXml,
        Columns2,
        Command,
        FileDiff,
        FoldVertical,
        FolderGit2,
        FolderPlus,
        FolderSearch,
        FolderTree,
        Eraser,
        Funnel,
        GitBranch,
        GitCommitHorizontal,
        GitCompareArrows,
        GitMerge,
        GripVertical,
        House,
        Keyboard,
        Languages,
        Maximize2,
        Minimize2,
        Link,
        List,
        ListTree,
        LocateFixed,
        Lock,
        PanelLeft,
        Pencil,
        PanelBottom,
        PanelBottomDashed,
        PanelRight,
        Pin,
        RotateCcw,
        Rows2,
        Save,
        Scissors,
        ScrollText,
        ShieldAlert,
        Sparkles,
        SquareTerminal,
        Star,
        StarFill,
        Tag,
        TextWrap,
        Trash,
        UnfoldVertical,
    ]
);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match GitIcons.load(path)? {
            Some(icon) => Ok(Some(icon)),
            None => Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut all = GitIcons.list(path)?;
        all.extend(Assets.list(path)?);
        Ok(all)
    }
}
