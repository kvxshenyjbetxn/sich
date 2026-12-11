//! Asset source: gpui-kit's bundled Lucide icons plus any extra icons we register.

use std::borrow::Cow;

use gpui_kit::{AssetSource, SharedString};

gpui_kit::assets::icon_assets!(ExtraIcons, [
    SquareTerminal,
    Settings,
    House,
    Folder,
    FolderPlus,
    Layers,
    GitBranch,
    FileDiff,
    Columns2,
    Rows2,
    TextWrap,
    Plus,
    RefreshCw,
    Ellipsis,
    Trash,
    ChevronRight,
    ChevronDown,
    Terminal,
    LoaderCircle,
    CircleAlert,
    CircleCheck,
    CircleX,
    Archive,
    ArchiveRestore,
    Circle,
    Timer,
    Download,
    GitPullRequest,
    GitPullRequestDraft,
    GitPullRequestClosed,
    GitMerge,
    Clock,
    ListTree,
    MessageSquarePlus,
    Pencil,
    Reply,
    Send,
    Image,
    ImageOff,
    CircleDot,
    CircleSlash,
    MessageSquare,
    Milestone,
    Tag,
    GitFork,
    BookMarked,
    FilePen,
    FilePlus,
    ListTodo,
    Wrench,
    CircleQuestionMark,
]);

/// Agent icons (single-color SVGs, tinted at render time): `(asset path, bytes)`.
pub const AGENT_SVGS: &[(&str, &[u8])] = &[
    ("agents/claude.svg", include_bytes!("../assets/agents/claude.svg")),
    ("agents/codex.svg", include_bytes!("../assets/agents/codex.svg")),
    ("agents/gemini.svg", include_bytes!("../assets/agents/gemini.svg")),
    ("agents/generic.svg", include_bytes!("../assets/agents/generic.svg")),
    ("agents/omp.svg", include_bytes!("../assets/agents/omp.svg")),
];

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = AGENT_SVGS.iter().find(|(p, _)| *p == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.extend(AGENT_SVGS.iter().filter(|(p, _)| p.starts_with(path)).map(|(p, _)| SharedString::from(*p)));
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_banner_timer_icon_is_registered() {
        let svg = AppAssets.load("icons/timer.svg").unwrap().expect("timer icon must be registered");
        assert!(std::str::from_utf8(&svg).unwrap().contains("<svg"));
    }

    #[test]
    fn pull_request_glyph_icons_are_registered() {
        for name in [
            "git-pull-request", "git-pull-request-draft", "git-pull-request-closed", "git-merge",
            "clock", "list-tree", "message-square-plus", "pencil", "reply", "send",
        ] {
            let svg = AppAssets.load(&format!("icons/{name}.svg")).unwrap().unwrap_or_else(|| panic!("{name}"));
            assert!(std::str::from_utf8(&svg).unwrap().contains("<svg"), "{name}");
        }
    }

    #[test]
    fn agent_svgs_are_valid_looking_and_loadable() {
        for (path, bytes) in AGENT_SVGS {
            let text = std::str::from_utf8(bytes).expect("utf-8");
            assert!(text.contains("<svg") && text.contains("</svg>"), "{path}");
            assert!(text.contains("currentColor"), "{path} must be tintable");
            let loaded = AppAssets.load(path).unwrap().expect("loadable");
            assert_eq!(loaded.as_ref(), *bytes);
        }
    }
}
