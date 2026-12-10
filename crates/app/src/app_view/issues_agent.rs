//! The Issues tab's link to the rest of the app: which repository it shows, pasting a report line
//! into the agent terminal, and the "new worktree + Claude" flow (create the worktree, wait for it
//! to show up, open a terminal in it that runs `claude "<line>"`).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::*;
use crate::issues_store::agent::{claude_command, host_shell, worktree_name};
use crate::issues_store::{IssuesCtx, IssuesEvent};

/// How long a requested worktree is waited for.
const PENDING_TTL: Duration = Duration::from_secs(90);

/// A worktree requested for an issue; the terminal opens once it appears.
pub(super) struct PendingIssueAgent {
    pub root: PathBuf,
    pub name: String,
    pub command: String,
    pub started: Instant,
}

/// The pending request a created worktree answers: same project root and a branch with the
/// requested name.
pub(super) fn matching(pending: &[PendingIssueAgent], root: &Path, branch: Option<&str>) -> Option<usize> {
    let branch = branch?;
    pending
        .iter()
        .position(|p| crate::workspace::same_path(&p.root, root) && p.name.eq_ignore_ascii_case(branch))
}

/// Names already used by the project's worktrees (branch names and folder names).
pub(super) fn used_names(project: &ProjectInfo) -> Vec<String> {
    project
        .worktrees
        .iter()
        .flat_map(|w| {
            let folder = w.path.file_name().map(|n| n.to_string_lossy().into_owned());
            w.branch.clone().into_iter().chain(folder)
        })
        .collect()
}

impl AppView {
    pub(super) fn issues_tab_visible(&self, cx: &gpui_kit::App) -> bool {
        self.pr_store.read(cx).github_repo_for(self.ws.selected.path()).is_some()
    }

    /// Tells the store which repository is selected and whether the tab is on screen, and drops
    /// stale or failed worktree requests.
    pub(super) fn sync_issues(&mut self, cx: &mut Context<Self>) {
        let path = self.ws.selected.path().map(Path::to_path_buf);
        let repo = self.pr_store.read(cx).github_repo_for(path.as_deref());
        let ctx = path.zip(repo).map(|(worktree, repo)| IssuesCtx { worktree, repo });
        let visible = self.right_panel.open && !self.hidden_to_tray && self.effective_right_tab(cx) == RightTab::Issues;
        let active = self.window_active && !self.hidden_to_tray;
        self.issues_store.update(cx, |store, cx| store.set_context(ctx, visible, active, cx));

        self.pending_issue_agents.retain(|p| p.started.elapsed() <= PENDING_TTL);
        if self.pending_issue_agents.is_empty() {
            return;
        }
        if let Some((op, message, at)) = self.client.last_error() {
            let failed = |p: &PendingIssueAgent| at >= p.started;
            if op == "create_worktree" && self.pending_issue_agents.iter().any(failed) {
                self.pending_issue_agents.retain(|p| !failed(p));
                self.issues_store.update(cx, |store, cx| store.report_error(message, cx));
            }
        }
    }

    pub(super) fn on_issues_event(&mut self, event: &IssuesEvent, window: &mut Window, cx: &mut Context<Self>) {
        let lang = settings::language(cx);
        match event {
            IssuesEvent::Paste { worktree, text } => {
                if !self.try_send_to_agent(worktree, text, window, cx) {
                    let message = tr(lang, Tr::PrNoAgentTerminal).to_owned();
                    self.issues_store.update(cx, |store, cx| store.report_error(message, cx));
                }
            }
            IssuesEvent::Worktree { worktree, number, title, line } => {
                let Some(project) = self
                    .projects
                    .iter()
                    .find(|p| p.worktrees.iter().any(|w| crate::workspace::same_path(&w.path, worktree)))
                else {
                    let message = tr(lang, Tr::IssuesNoProject).to_owned();
                    self.issues_store.update(cx, |store, cx| store.report_error(message, cx));
                    return;
                };
                let Some(command) = claude_command(line, host_shell(cfg!(windows))) else {
                    let message = tr(lang, Tr::IssuesCommandUnsafe).to_owned();
                    self.issues_store.update(cx, |store, cx| store.report_error(message, cx));
                    return;
                };
                let name = worktree_name(*number, title, &used_names(project));
                let (id, root) = (project.id, project.path.clone());
                self.pending_issue_agents.push(PendingIssueAgent {
                    root,
                    name: name.clone(),
                    command,
                    started: Instant::now(),
                });
                notifications::show_info(tr(lang, Tr::IssuesWorktreeStarting).replace("{name}", &name), window, cx);
                self.create_worktree(id, name, None, cx);
            }
        }
    }

    /// A worktree was created: when it is the one an issue asked for, returns its command.
    pub(super) fn take_issue_command(&mut self, root: &Path, path: &Path) -> Option<String> {
        let branch = self
            .projects
            .iter()
            .flat_map(|p| p.worktrees.iter())
            .find(|w| crate::workspace::same_path(&w.path, path))
            .and_then(|w| w.branch.clone());
        let index = matching(&self.pending_issue_agents, root, branch.as_deref())?;
        Some(self.pending_issue_agents.remove(index).command)
    }

    /// Opens a terminal in `key` that runs `command`.
    pub(super) fn open_issue_agent(&mut self, key: WorkspaceKey, command: &str, cx: &mut Context<Self>) {
        let snap = self.client.snapshot();
        let infos: Vec<TerminalInfo> = snap.terminals.iter().map(|t| t.info.clone()).collect();
        let size = self
            .ws
            .active_in(&self.ws.selected, &terminals_in(&self.ws.selected, &infos))
            .and_then(|a| snap.terminals.iter().find(|t| t.info.id == a))
            .map(|t| t.session.size())
            .unwrap_or((DEFAULT_COLS, DEFAULT_ROWS));
        self.next_restore_token += 1;
        let token = self.next_restore_token;
        let dir = key.path().map(PathBuf::from);
        if self.client.open_command_tab(dir.clone(), dir, size, token, command) {
            self.track_terminal_open(token, key, TerminalOpenKind::IssueAgent, cx);
        } else {
            let message = tr(settings::language(cx), Tr::IssuesClaudeOpenFailed).to_owned();
            self.issues_store.update(cx, |store, cx| store.report_error(message, cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(root: &str, name: &str) -> PendingIssueAgent {
        PendingIssueAgent { root: PathBuf::from(root), name: name.into(), command: "claude \"x\"".into(), started: Instant::now() }
    }

    #[test]
    fn a_created_worktree_matches_by_root_and_branch() {
        let list = [pending("/p/a", "issue-1-x"), pending("/p/b", "issue-2-y")];
        assert_eq!(matching(&list, Path::new("/p/b"), Some("issue-2-y")), Some(1));
        assert_eq!(matching(&list, Path::new("/p/b"), Some("ISSUE-2-Y")), Some(1));
        assert_eq!(matching(&list, Path::new("/p/a"), Some("issue-2-y")), None);
        assert_eq!(matching(&list, Path::new("/p/a"), None), None);
        assert_eq!(matching(&[], Path::new("/p/a"), Some("issue-1-x")), None);
    }
}
