//! The "Files" tab of the right panel: a lazy file tree of the selected worktree (like Zed or
//! VS Code) that opens files in editor tabs, or read-only for viewing.
//!
//! The tree model is pure and tested in `files_panel/tree.rs`. All disk and git work (listing,
//! `git check-ignore`) runs on the background executor; this file holds the small pure decisions
//! (what the panel shows, which menu entries a row has, when the timer refreshes) and the view.
//!
//! State is kept per root for the session (expansion survives switching projects) and is not
//! persisted.

mod tree;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName as Ic;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, Theme, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div,
    px, uniform_list,
};
use sich_git::Repo;

use crate::app_view::AppView;
use crate::i18n::{self, Language, Tr, tr};
use crate::session::RightTab;
use crate::settings;
use tree::{DirState, Entry, FileTree, Listing, Row};

/// Entries kept per directory.
const LIST_LIMIT: usize = 5000;
/// Re-list period while the tab is visible and the window is active.
const TICK: Duration = Duration::from_secs(2);
const ROW_H: f32 = 24.;
const HEADER_H: f32 = 32.;

// ---------------------------------------------------------------------------------------------
// Pure decisions
// ---------------------------------------------------------------------------------------------

/// What the whole panel shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Body {
    NoProject,
    Loading,
    Error(String),
    Empty,
    Tree,
}

pub(crate) fn body_kind(root: Option<&Path>, tree: Option<&FileTree>) -> Body {
    let (Some(root), Some(tree)) = (root, tree) else { return Body::NoProject };
    match tree.dirs.get(root) {
        None | Some(DirState::Loading) => Body::Loading,
        Some(DirState::Error(message)) => Body::Error(message.clone()),
        Some(DirState::Loaded { entries, truncated }) if entries.is_empty() && *truncated == 0 => Body::Empty,
        Some(DirState::Loaded { .. }) => Body::Tree,
    }
}

/// The periodic re-listing runs only while the tab is on screen in an active window, with a
/// root, and never two at once.
pub(crate) fn tick_due(visible: bool, window_active: bool, refreshing: bool, has_root: bool) -> bool {
    visible && window_active && !refreshing && has_root
}

/// Left padding of a row at `depth`.
pub(crate) fn row_pad(depth: usize) -> f32 {
    8. + depth as f32 * 12.
}

/// The folder name shown in the header (the full path for roots without a name, like `C:\`).
pub(crate) fn root_label(root: &Path) -> String {
    root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.display().to_string())
}

/// What Ctrl+Shift+E (Cmd+Shift+E on macOS) does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FilesShortcut {
    /// The panel is open on Files: close it.
    Close,
    /// Open the panel on Files (also when it shows another tab).
    Show,
}

pub(crate) fn files_shortcut_action(panel_open: bool, tab: RightTab) -> FilesShortcut {
    if panel_open && tab == RightTab::Files { FilesShortcut::Close } else { FilesShortcut::Show }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuAction {
    Open,
    OpenReadOnly,
    OpenDefault,
    Reveal,
    CopyPath,
    CopyRelative,
}

const FILE_MENU: [(MenuAction, Tr); 6] = [
    (MenuAction::Open, Tr::FileTreeOpen),
    (MenuAction::OpenReadOnly, Tr::FileTreeOpenReadOnly),
    (MenuAction::OpenDefault, Tr::CtxOpenDefault),
    (MenuAction::Reveal, Tr::CtxShowInFolder),
    (MenuAction::CopyPath, Tr::CtxCopyPath),
    (MenuAction::CopyRelative, Tr::FileTreeCopyRelativePath),
];

const DIR_MENU: [(MenuAction, Tr); 3] = [
    (MenuAction::Reveal, Tr::CtxShowInFolder),
    (MenuAction::CopyPath, Tr::CtxCopyPath),
    (MenuAction::CopyRelative, Tr::FileTreeCopyRelativePath),
];

/// The context menu of a row, in order, with labels.
pub(crate) fn menu_for(is_dir: bool) -> &'static [(MenuAction, Tr)] {
    if is_dir { &DIR_MENU } else { &FILE_MENU }
}

/// What a copy action puts on the clipboard (`None` for the other actions).
pub(crate) fn copy_text(action: MenuAction, path: &Path, root: &Path) -> Option<String> {
    match action {
        MenuAction::CopyPath => Some(path.display().to_string()),
        MenuAction::CopyRelative => Some(tree::relative_display(root, path)),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Background work
// ---------------------------------------------------------------------------------------------

/// One directory to (re-)read.
pub(crate) struct DirReq {
    pub dir: PathBuf,
    /// The directory itself is ignored, so is everything in it (no need to ask Git).
    pub inherit_ignored: bool,
    /// What the tree holds now (to skip unchanged listings).
    pub old: Option<DirState>,
}

pub(crate) struct JobResult {
    /// The repository, when this job had to open it (`Some(None)` = not a repository).
    pub repo: Option<Option<Repo>>,
    /// The listings to apply.
    pub dirs: Vec<(PathBuf, Result<Listing, String>)>,
}

/// Lists the directories, then marks ignored entries. `repo` is `None` when it was not opened yet
/// (it is opened here, on the background thread). With `only_changed`, listings that look the
/// same as `old` are dropped from the result (no ignore check, nothing to apply).
pub(crate) fn run_job(root: &Path, repo: Option<Option<Repo>>, reqs: Vec<DirReq>, only_changed: bool, limit: usize) -> JobResult {
    let (repo, opened) = match repo {
        Some(repo) => (repo, None),
        None => {
            let repo = Repo::open(root).ok();
            (repo.clone(), Some(repo))
        }
    };
    let mut dirs = Vec::new();
    for req in reqs {
        let mut result = tree::list_dir(&req.dir, limit);
        if only_changed && !tree::result_changed(req.old.as_ref(), &result) {
            continue;
        }
        if let Ok((entries, _)) = &mut result {
            mark_ignored(entries, req.inherit_ignored, repo.as_ref());
        }
        dirs.push((req.dir, result));
    }
    JobResult { repo: opened, dirs }
}

fn mark_ignored(entries: &mut [Entry], inherit: bool, repo: Option<&Repo>) {
    if inherit {
        tree::mark_all_ignored(entries);
        return;
    }
    let Some(repo) = repo else { return };
    let queries = tree::ignore_queries(entries, repo.root());
    if queries.is_empty() {
        return;
    }
    // A failing check only means nothing is dimmed.
    if let Ok(ignored) = repo.ignored_paths(&queries) {
        tree::apply_ignored(entries, repo.root(), &ignored);
    }
}

// ---------------------------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------------------------

struct RootData {
    tree: FileTree,
    /// `None` = not opened yet; `Some(None)` = not a Git repository.
    repo: Option<Option<Repo>>,
}

pub(crate) struct FilesPanel {
    app: WeakEntity<AppView>,
    roots: HashMap<PathBuf, RootData>,
    /// The selected path as given (to canonicalize only when it changes).
    raw_root: Option<PathBuf>,
    root: Option<PathBuf>,
    visible: bool,
    /// A refresh runs in the background.
    refreshing: bool,
    /// A full refresh was asked for while one was running.
    pending_full: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Refresh {
    /// Re-read everything reachable, re-open the repository, re-check ignores.
    Full,
    /// The 2 s tick: apply only the directories whose listing changed.
    Tick,
}

impl FilesPanel {
    pub(crate) fn new(app: WeakEntity<AppView>, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let Ok(()) = this.update(cx, |panel, cx| {
                    let active = panel.app.upgrade().is_some_and(|app| app.read(cx).is_window_active());
                    if tick_due(panel.visible, active, panel.refreshing, panel.root.is_some()) {
                        panel.refresh(Refresh::Tick, cx);
                    }
                }) else {
                    break;
                };
            }
        })
        .detach();
        Self { app, roots: HashMap::new(), raw_root: None, root: None, visible: false, refreshing: false, pending_full: false }
    }

    /// The selected worktree path and whether the tab is on screen. Nothing is read while hidden.
    pub(crate) fn set_target(&mut self, root: Option<&Path>, visible: bool, cx: &mut Context<Self>) {
        let mut changed = false;
        if self.raw_root.as_deref() != root {
            self.raw_root = root.map(Path::to_path_buf);
            self.root = root.map(|p| dunce::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
            if let Some(root) = &self.root {
                self.roots.entry(root.clone()).or_insert_with(|| RootData { tree: FileTree::new(root.clone()), repo: None });
            }
            changed = true;
        }
        let shown = visible && self.root.is_some();
        let became_visible = shown && !self.visible;
        let moved_while_visible = shown && changed;
        self.visible = shown;
        if became_visible || moved_while_visible {
            self.refresh(Refresh::Full, cx);
        }
        if changed || became_visible {
            cx.notify();
        }
    }

    pub(crate) fn on_activated(&mut self, cx: &mut Context<Self>) {
        if self.visible {
            self.refresh(Refresh::Full, cx);
        }
    }

    fn refresh(&mut self, mode: Refresh, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        if self.refreshing {
            if mode == Refresh::Full {
                self.pending_full = true;
            }
            return;
        }
        let Some(data) = self.roots.get_mut(&root) else { return };
        data.tree.dirs.entry(root.clone()).or_insert(DirState::Loading);
        let reqs = requests(&data.tree, data.tree.refresh_targets());
        let repo = if mode == Refresh::Full { None } else { data.repo.clone() };
        self.refreshing = true;
        self.spawn_job(root, repo, reqs, mode == Refresh::Tick, true, cx);
        cx.notify();
    }

    /// Runs `run_job` in the background and applies it. `refresh` jobs own the `refreshing` flag.
    fn spawn_job(&mut self, root: PathBuf, repo: Option<Option<Repo>>, reqs: Vec<DirReq>, only_changed: bool, refresh: bool, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let job_root = root.clone();
            let result = cx.background_executor().spawn(async move { run_job(&job_root, repo, reqs, only_changed, LIST_LIMIT) }).await;
            let _ = this.update(cx, |panel, cx| panel.finish_job(&root, result, refresh, cx));
        })
        .detach();
    }

    fn finish_job(&mut self, root: &Path, result: JobResult, refresh: bool, cx: &mut Context<Self>) {
        if let Some(data) = self.roots.get_mut(root) {
            if let Some(repo) = result.repo {
                data.repo = Some(repo);
            }
            for (dir, listing) in result.dirs {
                // A directory that was dropped meanwhile (its parent vanished) stays dropped.
                if dir == root || data.tree.dirs.contains_key(&dir) {
                    data.tree.set_listing(&dir, listing);
                }
            }
        }
        if refresh {
            self.refreshing = false;
            if std::mem::take(&mut self.pending_full) {
                self.refresh(Refresh::Full, cx);
            }
        }
        cx.notify();
    }

    fn toggle_dir(&mut self, dir: &Path, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else { return };
        let Some(data) = self.roots.get_mut(&root) else { return };
        if data.tree.toggle(dir) {
            let reqs = requests(&data.tree, vec![dir.to_path_buf()]);
            let repo = data.repo.clone();
            self.spawn_job(root, repo, reqs, false, false, cx);
        }
        cx.notify();
    }

    fn collapse_all(&mut self, cx: &mut Context<Self>) {
        if let Some(data) = self.root.as_ref().and_then(|root| self.roots.get_mut(root)) {
            data.tree.collapse_all();
            cx.notify();
        }
    }
}

fn requests(tree: &FileTree, dirs: Vec<PathBuf>) -> Vec<DirReq> {
    dirs.into_iter()
        .map(|dir| DirReq { inherit_ignored: tree.children_inherit_ignored(&dir), old: tree.dirs.get(&dir).cloned(), dir })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Row actions (they run outside the panel, on the app)
// ---------------------------------------------------------------------------------------------

fn run_action(action: MenuAction, path: &Path, root: &Path, app: &WeakEntity<AppView>, window: &mut Window, cx: &mut App) {
    match action {
        MenuAction::Open | MenuAction::OpenReadOnly => {
            let (path, read_only) = (path.to_path_buf(), action == MenuAction::OpenReadOnly);
            let _ = app.update(cx, |app, cx| app.open_file_tab(path, read_only, window, cx));
        }
        MenuAction::OpenDefault => crate::os::open_default(path),
        MenuAction::Reveal => crate::os::reveal_in_file_manager(path),
        MenuAction::CopyPath | MenuAction::CopyRelative => {
            if let Some(text) = copy_text(action, path, root) {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        }
    }
}

fn entry_menu(menu: PopupMenu, entry: &Entry, root: &Path, app: &WeakEntity<AppView>, lang: Language) -> PopupMenu {
    let mut menu = menu;
    for &(action, label) in menu_for(entry.is_dir) {
        let (path, root, app) = (entry.path.clone(), root.to_path_buf(), app.clone());
        menu = menu.item(PopupMenuItem::new(tr(lang, label)).on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            run_action(action, &path, &root, &app, window, cx);
        }));
    }
    menu
}

// ---------------------------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------------------------

struct RowEnv {
    rows: Arc<Vec<Row>>,
    root: PathBuf,
    active: Option<PathBuf>,
    app: WeakEntity<AppView>,
    panel: WeakEntity<FilesPanel>,
    lang: Language,
    theme: Theme,
}

fn note_row(depth: usize, text: String, color: Hsla) -> AnyElement {
    h_flex()
        .w_full()
        .h(px(ROW_H))
        .pl(px(row_pad(depth) + 16.))
        .pr_2()
        .items_center()
        .child(div().min_w_0().truncate().text_size(px(11.5)).italic().text_color(color).child(text))
        .into_any_element()
}

fn render_row(index: usize, env: &RowEnv) -> AnyElement {
    let theme = &env.theme;
    let muted = theme.muted_foreground;
    match &env.rows[index] {
        Row::Loading { depth } => note_row(*depth, tr(env.lang, Tr::FileTreeLoading).to_owned(), muted),
        Row::Empty { depth } => note_row(*depth, tr(env.lang, Tr::FileTreeEmptyFolder).to_owned(), muted),
        Row::Truncated { depth, count } => note_row(*depth, i18n::files_more(env.lang, *count), muted),
        Row::Error { depth, message } => note_row(*depth, message.clone(), theme.danger),
        Row::Entry { depth, entry, expanded } => render_entry(index, *depth, entry, *expanded, env),
    }
}

fn render_entry(index: usize, depth: usize, entry: &Entry, expanded: bool, env: &RowEnv) -> AnyElement {
    let theme = &env.theme;
    let color = if entry.ignored { theme.muted_foreground.opacity(0.55) } else { theme.foreground };
    let group = SharedString::from(format!("files-row-{index}"));
    let selected = !entry.is_dir && env.active.as_deref() == Some(entry.path.as_path());

    let chevron = div()
        .flex_shrink_0()
        .size(px(12.))
        .flex()
        .items_center()
        .justify_center()
        .children(entry.is_dir.then(|| {
            Icon::new(if expanded { Ic::ChevronDown } else { Ic::ChevronRight }).size(px(12.)).text_color(theme.muted_foreground)
        }));
    let icon = match (entry.is_dir, expanded) {
        (true, true) => Ic::FolderOpen,
        (true, false) => Ic::FolderClosed,
        (false, _) => Ic::File,
    };

    let (app, panel, path, is_dir) = (env.app.clone(), env.panel.clone(), entry.path.clone(), entry.is_dir);
    let (menu_entry, menu_root, menu_app, lang) = (entry.clone(), env.root.clone(), env.app.clone(), env.lang);
    let (more_entry, more_root, more_app) = (entry.clone(), env.root.clone(), env.app.clone());

    let more = div()
        .absolute()
        .top(px(1.))
        .right(px(4.))
        .invisible()
        .group_hover(group.clone(), |style| style.visible())
        .rounded_md()
        .bg(theme.sidebar)
        // The button must not also click the row underneath.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            Button::new(("files-more", index))
                .ghost()
                .xsmall()
                .icon(Icon::new(Ic::Ellipsis))
                .tooltip(tr(lang, Tr::MoreActions))
                .dropdown_menu(move |menu, _, _| entry_menu(menu, &more_entry, &more_root, &more_app, lang)),
        );

    let row = h_flex()
        .id(("files-row", index))
        .group(group)
        .relative()
        .w_full()
        .h(px(ROW_H))
        .pl(px(row_pad(depth)))
        .pr(px(8.))
        .gap(px(4.))
        .items_center()
        .cursor_pointer()
        .child(chevron)
        .child(div().flex_shrink_0().mr(px(2.)).child(Icon::new(icon).size(px(14.)).text_color(color)))
        .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).text_color(color).child(entry.name.clone()))
        .child(more)
        .on_click(move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            let path = path.clone();
            if is_dir {
                let _ = panel.update(cx, |panel, cx| panel.toggle_dir(&path, cx));
            } else {
                let _ = app.update(cx, |app, cx| app.open_file_tab(path, false, window, cx));
            }
        });
    let row = if selected { row.bg(theme.list_active) } else { row.hover(|style| style.bg(theme.list_hover)) };
    row.context_menu(move |menu, _, _| entry_menu(menu, &menu_entry, &menu_root, &menu_app, lang)).into_any_element()
}

fn centered(text: String, color: Hsla) -> AnyElement {
    div().flex_1().w_full().p_4().text_size(px(12.5)).text_color(color).child(text).into_any_element()
}

impl FilesPanel {
    fn render_header(&self, root: &Path, lang: Language, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let full: SharedString = root.display().to_string().into();
        h_flex()
            .flex_shrink_0()
            .w_full()
            .h(px(HEADER_H))
            .px_2()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(Icon::new(Ic::Folder).size(px(14.)).flex_shrink_0().text_color(theme.muted_foreground))
            .child(
                div()
                    .id("files-root-name")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.foreground)
                    .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
                    .child(root_label(root)),
            )
            .child(
                Button::new("files-collapse-all")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(Ic::ChevronsUpDown))
                    .tooltip(tr(lang, Tr::FileTreeCollapseAll))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.collapse_all(cx))),
            )
            .child(
                Button::new("files-refresh")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(Ic::RefreshCw))
                    .tooltip(tr(lang, Tr::AgentsRefresh))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh(Refresh::Full, cx))),
            )
            .into_any_element()
    }
}

impl Render for FilesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = settings::language(cx);
        let theme = cx.theme().clone();
        let tree = self.root.as_ref().and_then(|root| self.roots.get(root)).map(|data| &data.tree);
        let body = body_kind(self.root.as_deref(), tree);
        let (Some(root), Some(tree)) = (self.root.clone(), tree) else {
            return centered(tr(lang, Tr::FileTreeSelectProject).to_owned(), theme.muted_foreground);
        };
        let content = match body {
            Body::NoProject => centered(tr(lang, Tr::FileTreeSelectProject).to_owned(), theme.muted_foreground),
            Body::Loading => centered(tr(lang, Tr::FileTreeLoading).to_owned(), theme.muted_foreground),
            Body::Error(message) => centered(message, theme.danger),
            Body::Empty => centered(tr(lang, Tr::FileTreeEmptyFolder).to_owned(), theme.muted_foreground),
            Body::Tree => {
                let rows = Arc::new(tree.visible_rows());
                let count = rows.len();
                let active = self.app.upgrade().and_then(|app| app.read(cx).active_file_path());
                let env = RowEnv { rows, root: root.clone(), active, app: self.app.clone(), panel: cx.weak_entity(), lang, theme: theme.clone() };
                uniform_list("files-list", count, move |range, _, _| range.map(|i| render_row(i, &env)).collect::<Vec<_>>())
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .into_any_element()
            }
        };
        let header = self.render_header(&root, lang, &theme, cx);
        v_flex().id("files-panel").size_full().min_h_0().child(header).child(content).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree_with(root: &str, state: Option<DirState>) -> FileTree {
        let mut tree = FileTree::new(PathBuf::from(root));
        if let Some(state) = state {
            tree.dirs.insert(PathBuf::from(root), state);
        }
        tree
    }

    fn file(name: &str) -> Entry {
        Entry { name: name.into(), path: PathBuf::from("/r").join(name), is_dir: false, is_symlink: false, ignored: false }
    }

    #[test]
    fn body_follows_the_root_state() {
        let root = Path::new("/r");
        assert_eq!(body_kind(None, None), Body::NoProject);
        assert_eq!(body_kind(Some(root), None), Body::NoProject);
        assert_eq!(body_kind(Some(root), Some(&tree_with("/r", None))), Body::Loading);
        assert_eq!(body_kind(Some(root), Some(&tree_with("/r", Some(DirState::Loading)))), Body::Loading);
        assert_eq!(body_kind(Some(root), Some(&tree_with("/r", Some(DirState::Error("denied".into()))))), Body::Error("denied".into()));
        let empty = DirState::Loaded { entries: vec![], truncated: 0 };
        assert_eq!(body_kind(Some(root), Some(&tree_with("/r", Some(empty)))), Body::Empty);
        let cut_only = DirState::Loaded { entries: vec![], truncated: 4 };
        assert_eq!(body_kind(Some(root), Some(&tree_with("/r", Some(cut_only)))), Body::Tree);
        let some = DirState::Loaded { entries: vec![file("a")], truncated: 0 };
        assert_eq!(body_kind(Some(root), Some(&tree_with("/r", Some(some)))), Body::Tree);
    }

    #[test]
    fn the_timer_runs_only_when_visible_active_idle_and_rooted() {
        assert!(tick_due(true, true, false, true));
        assert!(!tick_due(false, true, false, true));
        assert!(!tick_due(true, false, false, true));
        assert!(!tick_due(true, true, true, true));
        assert!(!tick_due(true, true, false, false));
    }

    #[test]
    fn the_shortcut_toggles_only_when_files_is_showing() {
        assert_eq!(files_shortcut_action(true, RightTab::Files), FilesShortcut::Close);
        assert_eq!(files_shortcut_action(false, RightTab::Files), FilesShortcut::Show);
        for tab in [RightTab::Git, RightTab::Pr, RightTab::Context, RightTab::Images, RightTab::Agents, RightTab::Issues] {
            assert_eq!(files_shortcut_action(true, tab), FilesShortcut::Show, "{tab:?}");
            assert_eq!(files_shortcut_action(false, tab), FilesShortcut::Show, "{tab:?}");
        }
    }

    #[test]
    fn row_padding_grows_by_twelve_per_level() {
        assert_eq!((row_pad(0), row_pad(1), row_pad(3)), (8., 20., 44.));
        assert_eq!((ROW_H, HEADER_H), (24., 32.));
    }

    #[test]
    fn root_label_is_the_folder_name_or_the_whole_path() {
        assert_eq!(root_label(Path::new("/work/sich")), "sich");
        assert_eq!(root_label(Path::new("/")), Path::new("/").display().to_string());
    }

    #[test]
    fn menus_differ_for_files_and_directories() {
        let files: Vec<MenuAction> = menu_for(false).iter().map(|(a, _)| *a).collect();
        assert_eq!(
            files,
            [
                MenuAction::Open,
                MenuAction::OpenReadOnly,
                MenuAction::OpenDefault,
                MenuAction::Reveal,
                MenuAction::CopyPath,
                MenuAction::CopyRelative
            ]
        );
        let dirs: Vec<MenuAction> = menu_for(true).iter().map(|(a, _)| *a).collect();
        assert_eq!(dirs, [MenuAction::Reveal, MenuAction::CopyPath, MenuAction::CopyRelative]);
    }

    #[test]
    fn copy_actions_produce_the_right_text() {
        let root = Path::new("/r");
        let path = Path::new("/r").join("src").join("a.rs");
        assert_eq!(copy_text(MenuAction::CopyPath, &path, root), Some(path.display().to_string()));
        assert_eq!(copy_text(MenuAction::CopyRelative, &path, root), Some(format!("src{}a.rs", std::path::MAIN_SEPARATOR)));
        for action in [MenuAction::Open, MenuAction::OpenReadOnly, MenuAction::OpenDefault, MenuAction::Reveal] {
            assert_eq!(copy_text(action, &path, root), None);
        }
    }

    #[test]
    fn every_files_string_exists_in_every_language() {
        for key in [
            Tr::FileTreeTab,
            Tr::FileTreeSelectProject,
            Tr::FileTreeLoading,
            Tr::FileTreeEmptyFolder,
            Tr::FileTreeCollapseAll,
            Tr::FileTreeOpen,
            Tr::FileTreeOpenReadOnly,
            Tr::FileTreeCopyRelativePath,
        ] {
            for lang in Language::ALL {
                assert!(!tr(lang, key).trim().is_empty(), "{key:?} {lang:?}");
            }
        }
        assert_eq!(i18n::files_more(Language::En, 7), "… 7 more");
        assert!(i18n::files_more(Language::Uk, 7).contains('7') && i18n::files_more(Language::Ru, 7).contains('7'));
    }

    fn req(dir: &Path, old: Option<DirState>) -> DirReq {
        DirReq { dir: dir.to_path_buf(), inherit_ignored: false, old }
    }

    #[test]
    fn a_job_lists_directories_without_a_repository_and_marks_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(temp.path()).unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("a.log"), "").unwrap();
        let result = run_job(&root, Some(None), vec![req(&root, None), req(&root.join("sub"), None)], false, 100);
        assert!(result.repo.is_none(), "an already known repo state is not reported again");
        assert_eq!(result.dirs.len(), 2);
        let (entries, cut) = result.dirs[0].1.as_ref().unwrap();
        assert_eq!((entries.len(), *cut), (2, 0));
        assert!(entries.iter().all(|e| !e.ignored));
    }

    #[test]
    fn a_job_drops_unchanged_listings_when_asked_and_keeps_failures() {
        let temp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(temp.path()).unwrap();
        std::fs::write(root.join("a"), "").unwrap();
        let first = run_job(&root, Some(None), vec![req(&root, None)], false, 100);
        let (entries, truncated) = first.dirs[0].1.clone().unwrap();
        let old = DirState::Loaded { entries, truncated };
        let same = run_job(&root, Some(None), vec![req(&root, Some(old.clone()))], true, 100);
        assert!(same.dirs.is_empty());
        std::fs::write(root.join("b"), "").unwrap();
        let changed = run_job(&root, Some(None), vec![req(&root, Some(old.clone()))], true, 100);
        assert_eq!(changed.dirs.len(), 1);
        let gone = root.join("gone");
        let failed = run_job(&root, Some(None), vec![req(&gone, Some(old))], true, 100);
        assert!(failed.dirs[0].1.is_err());
    }

    #[test]
    fn an_ignored_directory_marks_its_children_without_asking_git() {
        let temp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(temp.path()).unwrap();
        std::fs::write(root.join("x"), "").unwrap();
        let mut ignored = req(&root, None);
        ignored.inherit_ignored = true;
        let result = run_job(&root, Some(None), vec![ignored], false, 100);
        assert!(result.dirs[0].1.as_ref().unwrap().0.iter().all(|e| e.ignored));
    }

    #[test]
    fn a_job_marks_ignored_entries_in_a_git_repository() {
        let temp = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(temp.path()).unwrap();
        let mut git = std::process::Command::new("git");
        git.args(["init", "-q"]).arg(&root);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            git.creation_flags(0x0800_0000);
        }
        if !git.status().is_ok_and(|s| s.success()) {
            return; // no git here
        }
        std::fs::write(root.join(".gitignore"), "*.log\nbuild/\n").unwrap();
        std::fs::create_dir(root.join("build")).unwrap();
        std::fs::write(root.join("a.log"), "").unwrap();
        std::fs::write(root.join("a.txt"), "").unwrap();
        let result = run_job(&root, None, vec![req(&root, None)], false, 100);
        assert!(matches!(result.repo, Some(Some(_))), "the repo is opened by the job");
        let entries = &result.dirs[0].1.as_ref().unwrap().0;
        let marked: Vec<(&str, bool)> = entries.iter().map(|e| (e.name.as_str(), e.ignored)).collect();
        assert_eq!(marked, [("build", true), (".gitignore", false), ("a.log", true), ("a.txt", false)]);
    }
}
