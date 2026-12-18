//! The app's icons: Lucide's line glyphs (`assets/icons`, ISC license),
//! drawn as SVG images tinted with the color they stand in.

use std::cell::RefCell;
use std::collections::HashMap;

use base64::Engine as _;
use nsh_core::prelude::*;

/// A Lucide icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Icon {
    ArrowDownToLine,
    ArrowUpFromLine,
    Calendar,
    CaseSensitive,
    ChartColumn,
    Check,
    ChevronDown,
    ChevronRight,
    ChevronUp,
    ChevronsDownUp,
    ChevronsUpDown,
    CircleAlert,
    CircleCheck,
    CircleX,
    Clock,
    CloudUpload,
    Columns2,
    Copy,
    ExternalLink,
    File,
    FileArchive,
    FileBraces,
    FileCode,
    FileCog,
    FileImage,
    FileMusic,
    FileTerminal,
    FileText,
    FileType,
    FileVideoCamera,
    Files,
    Folder,
    FolderGit2,
    FolderOpen,
    GitBranch,
    GitBranchPlus,
    GitCommitHorizontal,
    GitCommitVertical,
    GitMerge,
    GitCompare,
    GitFork,
    Github,
    Globe,
    HardDrive,
    History,
    LayoutList,
    LoaderCircle,
    Lock,
    Maximize,
    Minus,
    Monitor,
    Moon,
    Pause,
    Pencil,
    Play,
    Plus,
    RefreshCw,
    Regex,
    RotateCcw,
    Rows2,
    Save,
    Search,
    SearchX,
    SquareTerminal,
    Sun,
    Tag,
    TextSearch,
    TextWrap,
    Trash,
    TriangleAlert,
    Undo2,
    UnfoldVertical,
    WholeWord,
    X,
}

impl Icon {
    fn svg(self) -> &'static str {
        match self {
            Icon::ArrowDownToLine => include_str!("../../assets/icons/arrow-down-to-line.svg"),
            Icon::ArrowUpFromLine => include_str!("../../assets/icons/arrow-up-from-line.svg"),
            Icon::Calendar => include_str!("../../assets/icons/calendar.svg"),
            Icon::CaseSensitive => include_str!("../../assets/icons/case-sensitive.svg"),
            Icon::ChartColumn => include_str!("../../assets/icons/chart-column.svg"),
            Icon::Check => include_str!("../../assets/icons/check.svg"),
            Icon::ChevronDown => include_str!("../../assets/icons/chevron-down.svg"),
            Icon::ChevronRight => include_str!("../../assets/icons/chevron-right.svg"),
            Icon::ChevronUp => include_str!("../../assets/icons/chevron-up.svg"),
            Icon::ChevronsDownUp => include_str!("../../assets/icons/chevrons-down-up.svg"),
            Icon::ChevronsUpDown => include_str!("../../assets/icons/chevrons-up-down.svg"),
            Icon::CircleAlert => include_str!("../../assets/icons/circle-alert.svg"),
            Icon::CircleCheck => include_str!("../../assets/icons/circle-check.svg"),
            Icon::CircleX => include_str!("../../assets/icons/circle-x.svg"),
            Icon::Clock => include_str!("../../assets/icons/clock.svg"),
            Icon::CloudUpload => include_str!("../../assets/icons/cloud-upload.svg"),
            Icon::Columns2 => include_str!("../../assets/icons/columns-2.svg"),
            Icon::Copy => include_str!("../../assets/icons/copy.svg"),
            Icon::ExternalLink => include_str!("../../assets/icons/external-link.svg"),
            Icon::File => include_str!("../../assets/icons/file.svg"),
            Icon::FileArchive => include_str!("../../assets/icons/file-archive.svg"),
            Icon::FileBraces => include_str!("../../assets/icons/file-braces.svg"),
            Icon::FileCode => include_str!("../../assets/icons/file-code.svg"),
            Icon::FileCog => include_str!("../../assets/icons/file-cog.svg"),
            Icon::FileImage => include_str!("../../assets/icons/file-image.svg"),
            Icon::FileMusic => include_str!("../../assets/icons/file-music.svg"),
            Icon::FileTerminal => include_str!("../../assets/icons/file-terminal.svg"),
            Icon::FileText => include_str!("../../assets/icons/file-text.svg"),
            Icon::FileType => include_str!("../../assets/icons/file-type.svg"),
            Icon::FileVideoCamera => include_str!("../../assets/icons/file-video-camera.svg"),
            Icon::Files => include_str!("../../assets/icons/files.svg"),
            Icon::Folder => include_str!("../../assets/icons/folder.svg"),
            Icon::FolderGit2 => include_str!("../../assets/icons/folder-git-2.svg"),
            Icon::FolderOpen => include_str!("../../assets/icons/folder-open.svg"),
            Icon::GitBranch => include_str!("../../assets/icons/git-branch.svg"),
            Icon::GitBranchPlus => include_str!("../../assets/icons/git-branch-plus.svg"),
            Icon::GitCommitHorizontal => {
                include_str!("../../assets/icons/git-commit-horizontal.svg")
            }
            Icon::GitCommitVertical => include_str!("../../assets/icons/git-commit-vertical.svg"),
            Icon::GitMerge => include_str!("../../assets/icons/git-merge.svg"),
            Icon::GitCompare => include_str!("../../assets/icons/git-compare.svg"),
            Icon::GitFork => include_str!("../../assets/icons/git-fork.svg"),
            Icon::Github => include_str!("../../assets/icons/github.svg"),
            Icon::HardDrive => include_str!("../../assets/icons/hard-drive.svg"),
            Icon::Globe => include_str!("../../assets/icons/globe.svg"),
            Icon::History => include_str!("../../assets/icons/history.svg"),
            Icon::LayoutList => include_str!("../../assets/icons/layout-list.svg"),
            Icon::LoaderCircle => include_str!("../../assets/icons/loader-circle.svg"),
            Icon::Lock => include_str!("../../assets/icons/lock.svg"),
            Icon::Maximize => include_str!("../../assets/icons/maximize.svg"),
            Icon::Minus => include_str!("../../assets/icons/minus.svg"),
            Icon::Monitor => include_str!("../../assets/icons/monitor.svg"),
            Icon::Moon => include_str!("../../assets/icons/moon.svg"),
            Icon::Pause => include_str!("../../assets/icons/pause.svg"),
            Icon::Pencil => include_str!("../../assets/icons/pencil.svg"),
            Icon::Play => include_str!("../../assets/icons/play.svg"),
            Icon::Plus => include_str!("../../assets/icons/plus.svg"),
            Icon::RefreshCw => include_str!("../../assets/icons/refresh-cw.svg"),
            Icon::Regex => include_str!("../../assets/icons/regex.svg"),
            Icon::RotateCcw => include_str!("../../assets/icons/rotate-ccw.svg"),
            Icon::Rows2 => include_str!("../../assets/icons/rows-2.svg"),
            Icon::Save => include_str!("../../assets/icons/save.svg"),
            Icon::Search => include_str!("../../assets/icons/search.svg"),
            Icon::SearchX => include_str!("../../assets/icons/search-x.svg"),
            Icon::SquareTerminal => include_str!("../../assets/icons/square-terminal.svg"),
            Icon::Sun => include_str!("../../assets/icons/sun.svg"),
            Icon::Tag => include_str!("../../assets/icons/tag.svg"),
            Icon::TextSearch => include_str!("../../assets/icons/text-search.svg"),
            Icon::TextWrap => include_str!("../../assets/icons/text-wrap.svg"),
            Icon::Trash => include_str!("../../assets/icons/trash.svg"),
            Icon::TriangleAlert => include_str!("../../assets/icons/triangle-alert.svg"),
            Icon::Undo2 => include_str!("../../assets/icons/undo-2.svg"),
            Icon::UnfoldVertical => include_str!("../../assets/icons/unfold-vertical.svg"),
            Icon::WholeWord => include_str!("../../assets/icons/whole-word.svg"),
            Icon::X => include_str!("../../assets/icons/x.svg"),
        }
    }

    /// The icon as a `data:` URI, made once per icon.
    pub fn uri(self) -> SharedString {
        thread_local! {
            static URIS: RefCell<HashMap<Icon, SharedString>> = RefCell::new(HashMap::new());
        }
        URIS.with(|uris| {
            uris.borrow_mut()
                .entry(self)
                .or_insert_with(|| {
                    let encoded = base64::engine::general_purpose::STANDARD.encode(self.svg());
                    format!("data:image/svg+xml;base64,{encoded}").into()
                })
                .clone()
        })
    }
}
