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
    Paperclip,
    Save,
    Square,
    SquareCheck,
]);

/// Agent icons (single-color SVGs, tinted at render time): `(asset path, bytes)`.
pub const AGENT_SVGS: &[(&str, &[u8])] = &[
    ("agents/claude.svg", include_bytes!("../assets/agents/claude.svg")),
    ("agents/codex.svg", include_bytes!("../assets/agents/codex.svg")),
    ("agents/gemini.svg", include_bytes!("../assets/agents/gemini.svg")),
    ("agents/generic.svg", include_bytes!("../assets/agents/generic.svg")),
    ("agents/omp.svg", include_bytes!("../assets/agents/omp.svg")),
];

pub const STOP_ICON: &str = "icons/stop.svg";

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if path == STOP_ICON {
            return Ok(Some(Cow::Borrowed(include_bytes!("../assets/icons/stop.svg"))));
        }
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
        if STOP_ICON.starts_with(path) {
            paths.push(STOP_ICON.into());
        }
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
    fn stop_icon_is_embedded_and_tintable() {
        let svg = AppAssets.load(STOP_ICON).unwrap().expect("stop icon must be registered");
        assert!(std::str::from_utf8(&svg).unwrap().contains(r#"fill="currentColor""#));
        assert!(AppAssets.list("icons/").unwrap().iter().any(|path| path.as_ref() == STOP_ICON));
    }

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

    /// Every icon the app names must load (bundled by gpui-kit or registered above); a missing one
    /// renders as an empty box.
    #[test]
    fn every_icon_used_in_the_app_is_embedded() {
        use gpui_kit::assets::IconName as Ic;
        let icons = [Ic::Archive, Ic::ArchiveRestore, Ic::ArrowDown, Ic::ArrowLeft, Ic::ArrowUp, Ic::BookMarked, Ic::Bot, Ic::Check, Ic::ChevronDown, Ic::ChevronLeft, Ic::ChevronRight, Ic::ChevronsUpDown, Ic::Circle, Ic::CircleAlert, Ic::CircleCheck, Ic::CircleDot, Ic::CircleQuestionMark, Ic::CircleSlash, Ic::CircleX, Ic::Clock, Ic::Close, Ic::Columns2, Ic::Copy, Ic::Cpu, Ic::Download, Ic::Ellipsis, Ic::ExternalLink, Ic::File, Ic::FileDiff, Ic::FilePen, Ic::FilePlus, Ic::FileText, Ic::Folder, Ic::FolderClosed, Ic::FolderOpen, Ic::FolderPlus, Ic::GitBranch, Ic::GitFork, Ic::GitMerge, Ic::GitPullRequest, Ic::GitPullRequestClosed, Ic::GitPullRequestDraft, Ic::Globe, Ic::House, Ic::Image, Ic::ImageOff, Ic::Layers, Ic::ListTodo, Ic::ListTree, Ic::LoaderCircle, Ic::MessageSquare, Ic::MessageSquarePlus, Ic::Milestone, Ic::Minus, Ic::Paperclip, Ic::Pencil, Ic::Play, Ic::Plus, Ic::RefreshCw, Ic::Reply, Ic::Rows2, Ic::Save, Ic::Search, Ic::Send, Ic::Square, Ic::SquareCheck, Ic::SquareTerminal, Ic::Terminal, Ic::TextWrap, Ic::Trash, Ic::Undo2, Ic::Wrench, Ic::PanelRight, Ic::Settings, Ic::Timer];
        let mut missing = Vec::new();
        for icon in icons {
            let path = icon.path();
            match AppAssets.load(&path) {
                Ok(Some(svg)) if std::str::from_utf8(&svg).is_ok_and(|t| t.contains("<svg")) => {}
                _ => missing.push(path),
            }
        }
        assert!(missing.is_empty(), "not embedded: {missing:?}");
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
