//! Data model of the PR store: what a fetch depends on, what a worktree's PR looks like, and the
//! blocking git/`gh` work (run on a background executor by the store).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use sich_git::forge::{
    ConflictSummary, ForgeError, GhExec, GitHub, HeadRef, MergeMethod, MergeState, Mergeable, PullRequest,
    RemoteRepo, RerunCall,
};
use sich_git::{Repo, RepoStatus};

use super::checks::ChecksState;
use super::schedule::FetchState;

/// Where pull requests of a worktree live. The branch is pushed to the push (head) remote, but
/// the pull requests live in the base repository: the same repository for a plain clone, the
/// upstream repository for a fork.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PrTarget {
    /// The push (head) remote.
    pub remote: String,
    /// The base repository: every `gh` call uses it as `--repo`.
    pub repo: RemoteRepo,
    /// Owner of the head repository when it differs from the base (cross-repository PRs).
    pub head_owner: Option<String>,
    /// The head repository (the fork the branch is pushed to) when it differs from the base.
    pub head_repo: Option<RemoteRepo>,
    /// A local remote pointing at the base repository, if there is one.
    pub base_remote: Option<String>,
    /// The branch pull requests normally target.
    pub base: Option<String>,
    /// The ref commits are counted against (`<remote>/<base>`), when it exists locally.
    pub base_ref: Option<String>,
}

impl PrTarget {
    /// The head of a pull request opened from `branch`.
    pub(crate) fn head_ref(&self, branch: &str) -> HeadRef {
        HeadRef::new(self.head_owner.clone(), branch)
    }

    /// The remote whose branches are offered as bases: the base remote, else the push remote.
    pub(crate) fn branches_remote(&self) -> &str {
        self.base_remote.as_deref().unwrap_or(&self.remote)
    }
}

/// Outcome of choosing the base repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BaseResolution {
    pub repo: RemoteRepo,
    pub remote: Option<String>,
    pub head_owner: Option<String>,
    pub cross_repo: bool,
}

/// Picks the base repository: the one `gh repo set-default` marked, else the parent of a fork
/// head repository (`fork_parent` is only called when needed), else the head repository itself.
pub(crate) fn resolve_base(
    remotes: &[(String, Option<RemoteRepo>)],
    gh_resolved: Option<&str>,
    push_remote: &str,
    head: &RemoteRepo,
    fork_parent: impl FnOnce() -> Option<RemoteRepo>,
) -> BaseResolution {
    let from_gh = gh_resolved
        .and_then(|name| remotes.iter().find(|(n, _)| n == name))
        .and_then(|(_, repo)| repo.clone())
        .filter(RemoteRepo::is_github);
    let repo = from_gh.or_else(fork_parent).unwrap_or_else(|| head.clone());
    let cross_repo = !repo.same_repo(head);
    let preferred = gh_resolved.into_iter().chain([push_remote]);
    let remote = preferred
        .chain(remotes.iter().map(|(name, _)| name.as_str()))
        .find_map(|name| {
            let (_, candidate) = remotes.iter().find(|(n, _)| n == name)?;
            candidate.as_ref().filter(|c| c.same_repo(&repo)).map(|_| name.to_owned())
        });
    BaseResolution {
        head_owner: cross_repo.then(|| head.owner.clone()),
        repo,
        remote,
        cross_repo,
    }
}

/// `<remote>/<base>`: the base remote's ref when there is a base remote, else the push remote's
/// ref when it exists, else nothing (no divergence hint).
pub(crate) fn choose_base_ref(
    base_remote: Option<&str>,
    push_remote: &str,
    base: &str,
    ref_exists: impl Fn(&str) -> bool,
) -> Option<String> {
    if let Some(remote) = base_remote {
        return Some(format!("{remote}/{base}"));
    }
    let candidate = format!("{push_remote}/{base}");
    ref_exists(&format!("refs/remotes/{candidate}")).then_some(candidate)
}

/// Parent repositories of fork head repositories, cached for the app session. Errors are not cached.
fn fork_parent_cache() -> &'static Mutex<HashMap<String, Option<RemoteRepo>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<RemoteRepo>>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

fn cached_fork_parent(dir: &std::path::Path, head: &RemoteRepo) -> Option<RemoteRepo> {
    let key = head.web_url().to_ascii_lowercase();
    if let Some(known) = fork_parent_cache().lock().ok()?.get(&key) {
        return known.clone();
    }
    let parent = GitHub::new(dir.to_path_buf(), head.clone()).fork_parent().ok()?;
    if let Ok(mut cache) = fork_parent_cache().lock() {
        cache.insert(key, parent.clone());
    }
    parent
}

/// What a PR fetch depends on. When it changes after a status refresh, something moved the
/// branch (an agent pushed, ran `gh pr create`, switched branch...). Background rows only know
/// the branch (`head_oid` is `None`: a "partial" key).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PrKey {
    pub branch: String,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub head_oid: Option<String>,
}

impl PrKey {
    /// A key built from the branch name alone (rows of the sidebar without a Git status).
    pub(crate) fn branch_only(branch: &str) -> Self {
        Self { branch: branch.to_owned(), upstream: None, ahead: 0, head_oid: None }
    }

    fn is_full(&self) -> bool {
        self.head_oid.is_some()
    }

    /// Whether `self` (the key of the last fetch) differs from `now` in a way that matters.
    /// A partial key can only tell the branch apart, so it never looks like a push happened.
    pub(crate) fn differs_from(&self, now: &Self) -> bool {
        if self.branch != now.branch {
            return true;
        }
        self.is_full() && now.is_full() && self != now
    }
}

/// `None` on a detached HEAD: pull requests need a branch.
pub(crate) fn pr_key(status: &RepoStatus) -> Option<PrKey> {
    Some(PrKey {
        branch: status.branch.clone()?,
        upstream: status.upstream.clone(),
        ahead: status.ahead,
        head_oid: status.head_oid.clone(),
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum PrView {
    /// Not a GitHub repository, no remote, or nothing to show yet.
    #[default]
    Hidden,
    Loading,
    GhMissing,
    NotAuthenticated,
    Error(String),
    NoPr,
    Pr(Box<PullRequest>),
}

impl PrView {
    pub(crate) fn pr(&self) -> Option<&PullRequest> {
        match self {
            Self::Pr(pr) => Some(pr),
            _ => None,
        }
    }

    /// `gh` itself is unusable: fetching more would only repeat the failure.
    pub(crate) fn gh_unusable(&self) -> bool {
        matches!(self, Self::GhMissing | Self::NotAuthenticated)
    }
}

/// Maps the result of `gh pr view` to what the section shows.
pub(crate) fn view_from_result(result: Result<Option<PullRequest>, ForgeError>) -> PrView {
    match result {
        Ok(Some(pr)) => PrView::Pr(Box::new(pr)),
        Ok(None) => PrView::NoPr,
        Err(ForgeError::GhMissing) => PrView::GhMissing,
        Err(ForgeError::NotAuthenticated) => PrView::NotAuthenticated,
        Err(ForgeError::Unsupported | ForgeError::NoBranch) => PrView::Hidden,
        Err(error) => PrView::Error(error.to_string()),
    }
}

/// A transient failure while refreshing keeps showing the data we already have.
pub(crate) fn merge_result(previous: &PrView, new: PrView) -> PrView {
    match (previous, &new) {
        (PrView::Pr(_), PrView::Error(_)) => previous.clone(),
        _ => new,
    }
}

pub(crate) fn fetch_view<E: GhExec>(gh: &GitHub<E>, head: &HeadRef) -> PrView {
    let mut result = gh.pr_for_branch(head);
    if let Ok(Some(pr)) = &mut result {
        fill_awaiting_approval(gh, pr);
    }
    view_from_result(result)
}

/// Workflow runs waiting for approval are not in `statusCheckRollup`; the checks rollup query
/// lists them. Only asked for open PRs that look healthy otherwise (a failure already makes the PR
/// red). Fails soft: on any error the count stays 0.
fn fill_awaiting_approval<E: GhExec>(gh: &GitHub<E>, pr: &mut PullRequest) {
    if !pr.is_open() || pr.summary().failed > 0 {
        return;
    }
    let Ok(rollup) = gh.check_rollup(pr.number) else { return };
    if rollup.head_oid.is_empty() || rollup.head_oid == pr.head_oid {
        pr.awaiting_approval = rollup.rows.iter().filter(|row| row.pending_approval).count() as u32;
    }
}

/// Per-worktree pull request state, cached by worktree path.
#[derive(Clone, Default)]
pub(crate) struct PrEntry {
    pub target: Option<PrTarget>,
    pub resolved_branch: Option<String>,
    pub resolved_at: Option<Instant>,
    pub resolving: bool,
    /// Manual refresh: resolve the target again even if the cache is fresh.
    pub force_resolve: bool,
    pub view: PrView,
    pub fetch: FetchState,
    pub divergence: Option<(u32, u32)>,
    pub div_in_flight: bool,
    pub busy: bool,
    pub action_error: Option<String>,
    /// Branch from the sidebar's worktree list (cheap, may lag behind a checkout).
    pub row_branch: Option<String>,
    /// Key from the Git panel's latest status; present only while the panel shows this worktree.
    pub status_key: Option<PrKey>,
    /// Detailed checks of the PR tab.
    pub checks: ChecksState,
    /// Local trial merge, only while GitHub says the PR conflicts.
    pub conflicts: Option<Result<ConflictSummary, String>>,
}

impl PrEntry {
    /// The freshest known branch: the Git status wins over the sidebar's list.
    pub(crate) fn branch(&self) -> Option<&str> {
        self.status_key
            .as_ref()
            .map(|key| key.branch.as_str())
            .or(self.row_branch.as_deref())
            .filter(|branch| !branch.is_empty())
    }

    pub(crate) fn key(&self) -> Option<PrKey> {
        self.status_key.clone().or_else(|| self.branch().map(PrKey::branch_only))
    }

    /// On the repository's default branch: there is nothing to open a pull request from.
    pub(crate) fn on_default_branch(&self) -> bool {
        match (self.branch(), self.target.as_ref().and_then(|target| target.base.as_deref())) {
            (Some(branch), Some(base)) => branch == base,
            _ => false,
        }
    }
}

/// The section exists only for a branch of a GitHub repository, and not on the default branch.
pub(crate) fn section_visible(enabled: bool, branch: Option<&str>, state: Option<&PrEntry>) -> bool {
    let (true, Some(branch), Some(state)) = (enabled, branch, state) else {
        return false;
    };
    if state.view == PrView::Hidden {
        return false;
    }
    state.target.as_ref().and_then(|target| target.base.as_deref()) != Some(branch)
}

/// Results computed for another branch than the one the worktree is on now are dropped.
pub(crate) fn result_is_current(entry_branch: Option<&str>, result_branch: &str) -> bool {
    entry_branch == Some(result_branch)
}

// ---------------------------------------------------------------------------------------------
// Background work
// ---------------------------------------------------------------------------------------------

/// Finds the push (head) remote and the base repository where pull requests live. Mostly git;
/// `gh` is asked (once per head repository) only for a fork's parent when `gh repo set-default`
/// did not already say.
pub(crate) fn resolve_target(repo: &Repo) -> Option<PrTarget> {
    let remote = repo.push_remote().ok().flatten()?;
    let head = repo.remote_repo().ok().flatten().filter(RemoteRepo::is_github)?;
    let remotes = repo.remotes().unwrap_or_default();
    let gh_resolved = repo.gh_resolved_base().ok().flatten();
    let root = repo.root().to_path_buf();
    let resolution = resolve_base(&remotes, gh_resolved.as_deref(), &remote, &head, || {
        cached_fork_parent(&root, &head)
    });
    let base = match resolution.remote.as_deref() {
        Some(base_remote) => repo.default_base(base_remote).ok().flatten(),
        None => GitHub::new(root, resolution.repo.clone())
            .default_branch()
            .ok()
            .or_else(|| repo.default_base(&remote).ok().flatten()),
    };
    let base_ref = base.as_deref().and_then(|base| {
        choose_base_ref(resolution.remote.as_deref(), &remote, base, |full| {
            repo.ref_exists(full).unwrap_or(false)
        })
    });
    Some(PrTarget {
        remote,
        head_repo: resolution.cross_repo.then(|| head.clone()),
        repo: resolution.repo,
        head_owner: resolution.head_owner,
        base_remote: resolution.remote,
        base,
        base_ref,
    })
}

pub(crate) struct Fetched {
    pub view: PrView,
    pub divergence: Option<(u32, u32)>,
    pub conflicts: Option<Result<ConflictSummary, String>>,
}

/// GitHub says the (open) PR cannot be merged because of conflicts.
pub(crate) fn is_conflicting(pr: &PullRequest) -> bool {
    pr.is_open() && (pr.mergeable == Mergeable::Conflicting || pr.merge_state == MergeState::Dirty)
}

/// `<remote>/<base>` of the PR's base branch: the target's own ref when the PR targets the default
/// branch, else the base remote's ref of that branch.
pub(crate) fn conflict_base_ref(target: &PrTarget, pr_base: &str) -> Option<String> {
    if pr_base.is_empty() || target.base.as_deref() == Some(pr_base) {
        return target.base_ref.clone();
    }
    target.base_remote.as_ref().map(|remote| format!("{remote}/{pr_base}"))
}

/// Trial merge of the PR head into its base. The PR's head commit is used when it exists locally,
/// else the checked-out commit.
fn conflict_summary(repo: &Repo, target: &PrTarget, pr: &PullRequest) -> Option<Result<ConflictSummary, String>> {
    if !is_conflicting(pr) {
        return None;
    }
    let base_ref = conflict_base_ref(target, &pr.base)?;
    let first = (!pr.head_oid.is_empty()).then(|| repo.conflict_summary(&pr.head_oid, &base_ref));
    let result = match first {
        Some(Ok(summary)) => Ok(summary),
        _ => repo.conflict_summary("HEAD", &base_ref),
    };
    Some(result.map_err(|error| error.to_string()))
}

pub(crate) fn divergence(repo: &Repo, target: &PrTarget) -> Option<(u32, u32)> {
    repo.base_divergence(target.base_ref.as_deref()?).ok()
}

pub(crate) fn fetch_pr(repo: &Repo, target: &PrTarget, branch: &str) -> Fetched {
    let divergence = divergence(repo, target);
    let view = if target.base.as_deref() == Some(branch) {
        PrView::NoPr
    } else {
        let gh = GitHub::new(repo.root().to_path_buf(), target.repo.clone());
        fetch_view(&gh, &target.head_ref(branch))
    };
    let conflicts = match &view {
        PrView::Pr(pr) => conflict_summary(repo, target, pr),
        _ => None,
    };
    Fetched { view, divergence, conflicts }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PrAction {
    Merge(MergeMethod),
    Ready(bool),
    Close,
    Reopen,
    Rerun(Vec<RerunCall>),
    EnableAutoMerge(MergeMethod),
    DisableAutoMerge,
}

pub(crate) fn run_action(
    repo: &Repo,
    target: &PrTarget,
    pr: &PullRequest,
    action: PrAction,
) -> Result<(), ForgeError> {
    let gh = GitHub::new(repo.root().to_path_buf(), target.repo.clone());
    match action {
        PrAction::Merge(method) => {
            gh.merge_pr(pr.number, method, &pr.head_oid)?;
            // Bring the merge result (and pruned branch) into the local remote-tracking refs.
            let _ = repo.fetch();
            Ok(())
        }
        PrAction::Ready(ready) => gh.set_ready(pr.number, ready),
        PrAction::Close => gh.close_pr(pr.number),
        PrAction::Reopen => gh.reopen_pr(pr.number),
        PrAction::Rerun(calls) => gh.rerun(&calls),
        PrAction::EnableAutoMerge(method) => gh.enable_auto_merge(&pr.node_id, method, &pr.head_oid),
        PrAction::DisableAutoMerge => gh.disable_auto_merge(pr.number),
    }
}

#[cfg(test)]
mod tests {
    use sich_git::forge::{GhOutput, PrState};

    use super::super::testutil::{Scripted, Sequence, ok_output, pr, remote, target};
    use super::*;

    fn rr(host: &str, owner: &str, name: &str) -> RemoteRepo {
        RemoteRepo { host: host.into(), owner: owner.into(), name: name.into() }
    }

    fn fork() -> RemoteRepo {
        rr("github.com", "kvx", "AE2")
    }

    fn upstream() -> RemoteRepo {
        rr("github.com", "GTNH", "AE2")
    }

    fn fork_remotes() -> Vec<(String, Option<RemoteRepo>)> {
        vec![("origin".into(), Some(fork())), ("upstream".into(), Some(upstream()))]
    }

    #[test]
    fn fork_with_gh_default_targets_upstream_with_owner_qualified_head() {
        let result = resolve_base(&fork_remotes(), Some("upstream"), "origin", &fork(), || {
            panic!("gh must not be asked when set-default is known")
        });
        assert_eq!(result.repo, upstream());
        assert_eq!(result.remote.as_deref(), Some("upstream"));
        assert_eq!(result.head_owner.as_deref(), Some("kvx"));
        assert!(result.cross_repo);
    }

    #[test]
    fn fork_without_gh_default_uses_the_fork_parent() {
        let result = resolve_base(&fork_remotes(), None, "origin", &fork(), || Some(upstream()));
        assert_eq!((result.repo, result.remote.as_deref()), (upstream(), Some("upstream")));
        assert_eq!(result.head_owner.as_deref(), Some("kvx"));
        assert!(result.cross_repo);
    }

    #[test]
    fn non_fork_targets_the_push_remote_itself() {
        let remotes = vec![("origin".to_owned(), Some(fork()))];
        let result = resolve_base(&remotes, None, "origin", &fork(), || None);
        assert_eq!(result, BaseResolution {
            repo: fork(),
            remote: Some("origin".into()),
            head_owner: None,
            cross_repo: false,
        });
    }

    #[test]
    fn base_without_a_local_remote_has_no_remote_name() {
        let remotes = vec![("origin".to_owned(), Some(fork()))];
        let result = resolve_base(&remotes, None, "origin", &fork(), || Some(upstream()));
        assert_eq!(result.repo, upstream());
        assert_eq!(result.remote, None);
        assert!(result.cross_repo);
        // A set-default marker pointing at a remote we cannot parse falls through to the parent.
        let unparsable = vec![("origin".to_owned(), Some(fork())), ("up".to_owned(), None)];
        let result = resolve_base(&unparsable, Some("up"), "origin", &fork(), || Some(upstream()));
        assert_eq!((result.repo, result.remote), (upstream(), None));
    }

    #[test]
    fn repository_comparison_ignores_case() {
        let remotes = vec![("origin".to_owned(), Some(rr("github.com", "KVX", "ae2")))];
        let result = resolve_base(&remotes, None, "origin", &fork(), || Some(rr("GitHub.com", "Kvx", "AE2")));
        assert!(!result.cross_repo);
        assert_eq!(result.head_owner, None);
        assert_eq!(result.remote.as_deref(), Some("origin"));
    }

    #[test]
    fn failed_fork_lookup_falls_back_to_the_head_repository() {
        let result = resolve_base(&fork_remotes(), None, "origin", &fork(), || None);
        assert_eq!(result.repo, fork());
        assert_eq!(result.remote.as_deref(), Some("origin"));
        assert!(!result.cross_repo);
    }

    #[test]
    fn base_ref_prefers_the_base_remote_then_an_existing_push_remote_ref() {
        let never = |_: &str| -> bool { panic!("not needed") };
        assert_eq!(choose_base_ref(Some("upstream"), "origin", "master", never).as_deref(), Some("upstream/master"));
        let exists = |full: &str| full == "refs/remotes/origin/master";
        assert_eq!(choose_base_ref(None, "origin", "master", exists).as_deref(), Some("origin/master"));
        assert_eq!(choose_base_ref(None, "origin", "main", exists), None);
    }

    #[test]
    fn target_head_ref_and_branch_remote() {
        let mut t = target(Some("main"));
        assert_eq!(t.head_ref("feat"), HeadRef::new(None, "feat"));
        assert_eq!(t.branches_remote(), "origin");
        t.head_owner = Some("kvx".into());
        t.base_remote = Some("upstream".into());
        assert_eq!(t.head_ref("feat"), HeadRef::new(Some("kvx".into()), "feat"));
        assert_eq!(t.branches_remote(), "upstream");
        t.base_remote = None;
        assert_eq!(t.branches_remote(), "origin");
    }

    #[test]
    fn a_pr_from_someone_elses_fork_is_not_shown() {
        let json = r#"{"number":3,"headRepositoryOwner":{"login":"stranger"}}"#;
        let output = GhOutput { code: Some(0), stdout: json.into(), stderr: String::new() };
        let gh = GitHub::with_exec(Scripted(output), ".".into(), upstream());
        let head = HeadRef::new(Some("kvx".into()), "feat");
        assert_eq!(fetch_view(&gh, &head), PrView::NoPr);
    }

    fn status(branch: Option<&str>) -> RepoStatus {
        RepoStatus {
            branch: branch.map(str::to_owned),
            head_oid: Some("aaaa".into()),
            upstream: Some("origin/feat".into()),
            ..RepoStatus::default()
        }
    }

    fn state_with(view: PrView, base: Option<&str>) -> PrEntry {
        PrEntry {
            target: Some(target(base)),
            view,
            ..PrEntry::default()
        }
    }

    #[test]
    fn key_needs_a_branch_and_tracks_head_upstream_and_ahead() {
        assert!(pr_key(&status(None)).is_none());
        let a = pr_key(&status(Some("feat"))).unwrap();
        let mut moved = status(Some("feat"));
        moved.ahead = 1;
        assert_ne!(a, pr_key(&moved).unwrap());
        let mut pushed = status(Some("feat"));
        pushed.head_oid = Some("bbbb".into());
        assert_ne!(a, pr_key(&pushed).unwrap());
        let mut no_upstream = status(Some("feat"));
        no_upstream.upstream = None;
        assert_ne!(a, pr_key(&no_upstream).unwrap());
        assert_eq!(a, pr_key(&status(Some("feat"))).unwrap());
    }

    #[test]
    fn partial_keys_only_notice_a_branch_change() {
        let full = pr_key(&status(Some("feat"))).unwrap();
        let partial = PrKey::branch_only("feat");
        assert!(!full.differs_from(&partial), "closing the panel is not a push");
        assert!(!partial.differs_from(&full));
        assert!(partial.differs_from(&PrKey::branch_only("other")));
        assert!(full.differs_from(&PrKey::branch_only("other")));
        let mut moved = full.clone();
        moved.ahead = 2;
        assert!(full.differs_from(&moved), "two full keys compare completely");
        assert!(!full.differs_from(&full.clone()));
    }

    #[test]
    fn entry_prefers_the_status_branch_and_knows_the_default_branch() {
        let mut entry = state_with(PrView::NoPr, Some("main"));
        assert_eq!(entry.branch(), None);
        assert!(entry.key().is_none());
        entry.row_branch = Some("feat".into());
        assert_eq!(entry.branch(), Some("feat"));
        assert_eq!(entry.key(), Some(PrKey::branch_only("feat")));
        entry.status_key = pr_key(&status(Some("other")));
        assert_eq!(entry.branch(), Some("other"));
        assert!(!entry.on_default_branch());
        entry.row_branch = Some("main".into());
        entry.status_key = None;
        assert!(entry.on_default_branch());
        entry.row_branch = Some(String::new());
        assert_eq!(entry.branch(), None);
        assert!(!state_with(PrView::NoPr, None).on_default_branch());
    }

    #[test]
    fn section_is_hidden_without_setting_branch_github_or_on_the_default_branch() {
        let shown = state_with(PrView::NoPr, Some("main"));
        assert!(section_visible(true, Some("feat"), Some(&shown)));
        assert!(!section_visible(false, Some("feat"), Some(&shown)));
        assert!(!section_visible(true, None, Some(&shown)));
        assert!(!section_visible(true, Some("feat"), None));
        assert!(!section_visible(true, Some("main"), Some(&shown)));
        let hidden = state_with(PrView::Hidden, Some("main"));
        assert!(!section_visible(true, Some("feat"), Some(&hidden)));
        let unknown_base = state_with(PrView::Loading, None);
        assert!(section_visible(true, Some("main"), Some(&unknown_base)));
    }

    #[test]
    fn gh_results_map_to_views() {
        assert_eq!(view_from_result(Ok(None)), PrView::NoPr);
        assert!(matches!(view_from_result(Ok(Some(pr(PrState::Open)))), PrView::Pr(_)));
        assert_eq!(view_from_result(Err(ForgeError::GhMissing)), PrView::GhMissing);
        assert_eq!(view_from_result(Err(ForgeError::NotAuthenticated)), PrView::NotAuthenticated);
        assert_eq!(view_from_result(Err(ForgeError::Unsupported)), PrView::Hidden);
        assert_eq!(view_from_result(Err(ForgeError::NoBranch)), PrView::Hidden);
        assert!(matches!(view_from_result(Err(ForgeError::TimedOut)), PrView::Error(text) if !text.is_empty()));
        assert_eq!(view_from_result(Err(ForgeError::Failed("boom".into()))), PrView::Error("boom".into()));
    }

    #[test]
    fn a_failed_refresh_keeps_the_known_pr_but_other_states_replace_it() {
        let known = PrView::Pr(Box::new(pr(PrState::Open)));
        assert_eq!(merge_result(&known, PrView::Error("x".into())), known);
        assert_eq!(merge_result(&known, PrView::NoPr), PrView::NoPr);
        assert_eq!(merge_result(&known, PrView::NotAuthenticated), PrView::NotAuthenticated);
        assert_eq!(merge_result(&PrView::Loading, PrView::Error("x".into())), PrView::Error("x".into()));
    }

    #[test]
    fn gh_unusable_covers_only_missing_and_unauthenticated() {
        assert!(PrView::GhMissing.gh_unusable());
        assert!(PrView::NotAuthenticated.gh_unusable());
        assert!(!PrView::Error("x".into()).gh_unusable());
        assert!(!PrView::NoPr.gh_unusable());
        assert!(!PrView::Loading.gh_unusable());
    }

    #[test]
    fn results_for_an_old_branch_are_not_current() {
        assert!(result_is_current(Some("feat"), "feat"));
        assert!(!result_is_current(Some("other"), "feat"));
        assert!(!result_is_current(None, "feat"));
    }

    #[test]
    fn fetch_view_classifies_gh_output() {
        let run = |code, stdout: &str, stderr: &str| {
            let output = GhOutput { code: Some(code), stdout: stdout.into(), stderr: stderr.into() };
            fetch_view(&GitHub::with_exec(Scripted(output), ".".into(), remote()), &HeadRef::new(None, "feat"))
        };
        assert_eq!(run(1, "", "no pull requests found for branch \"feat\""), PrView::NoPr);
        assert!(matches!(run(1, "", "boom"), PrView::Error(_) | PrView::NotAuthenticated));
        assert!(matches!(run(0, "not json", ""), PrView::Error(_)));
    }

    fn pr_json(state: &str, rollup: &str) -> String {
        format!(r#"{{"number":7,"state":"{state}","headRefOid":"abc","statusCheckRollup":[{rollup}]}}"#)
    }

    fn rollup_json(oid: &str, suites: usize) -> String {
        let suite = r#"{"databaseId":1,"conclusion":"ACTION_REQUIRED","app":{"name":"GitHub Actions"},"checkRuns":{"totalCount":0}}"#;
        let nodes = vec![suite; suites].join(",");
        format!(
            r#"{{"data":{{"repository":{{"pullRequest":{{"headRefOid":"{oid}","commits":{{"nodes":[{{"commit":{{"oid":"{oid}","statusCheckRollup":null,"checkSuites":{{"nodes":[{nodes}]}}}}}}]}}}}}}}}}}"#
        )
    }

    fn fetch_with(responses: Vec<Result<GhOutput, ForgeError>>) -> (PrView, Vec<Vec<String>>) {
        let exec = Sequence::new(responses);
        let gh = GitHub::with_exec(&exec, ".".into(), remote());
        let view = fetch_view(&gh, &HeadRef::new(None, "feat"));
        (view, exec.calls())
    }

    fn awaiting(view: &PrView) -> u32 {
        view.pr().expect("a PR").awaiting_approval
    }

    #[test]
    fn runs_awaiting_approval_are_counted_for_an_open_pr_without_failures() {
        let (view, calls) = fetch_with(vec![ok_output(&pr_json("OPEN", "")), ok_output(&rollup_json("abc", 2))]);
        assert_eq!(awaiting(&view), 2);
        assert_eq!(calls.len(), 2);
        assert_eq!(view.pr().unwrap().summary().failed, 2);
        let (view, _) = fetch_with(vec![ok_output(&pr_json("OPEN", "")), ok_output(&rollup_json("", 1))]);
        assert_eq!(awaiting(&view), 1, "an empty rollup head is accepted");
    }

    #[test]
    fn a_failing_rollup_query_keeps_the_pr_with_zero_awaiting() {
        let (view, calls) = fetch_with(vec![
            ok_output(&pr_json("OPEN", "")),
            Ok(GhOutput { code: Some(1), stdout: String::new(), stderr: "boom".into() }),
        ]);
        assert_eq!(calls.len(), 2);
        assert_eq!(awaiting(&view), 0);
        let (view, _) = fetch_with(vec![ok_output(&pr_json("OPEN", "")), ok_output("not json")]);
        assert_eq!(awaiting(&view), 0);
    }

    #[test]
    fn an_already_failing_pr_skips_the_rollup_query() {
        let failing = r#"{"__typename":"CheckRun","name":"ci","status":"COMPLETED","conclusion":"FAILURE"}"#;
        let (view, calls) = fetch_with(vec![ok_output(&pr_json("OPEN", failing))]);
        assert_eq!(calls.len(), 1);
        assert_eq!((awaiting(&view), view.pr().unwrap().summary().failed), (0, 1));
    }

    #[test]
    fn merged_and_closed_prs_skip_the_rollup_query() {
        for state in ["MERGED", "CLOSED"] {
            let (view, calls) = fetch_with(vec![ok_output(&pr_json(state, ""))]);
            assert_eq!(calls.len(), 1, "{state}");
            assert_eq!(awaiting(&view), 0);
        }
    }

    #[test]
    fn a_rollup_of_another_commit_is_ignored() {
        let (view, calls) = fetch_with(vec![ok_output(&pr_json("OPEN", "")), ok_output(&rollup_json("zzz", 2))]);
        assert_eq!(calls.len(), 2);
        assert_eq!(awaiting(&view), 0);
    }

    #[test]
    fn target_base_ref_joins_remote_and_base() {
        let state = state_with(PrView::NoPr, Some("main"));
        assert_eq!(state.target.as_ref().unwrap().base_ref.as_deref(), Some("origin/main"));
        let state = state_with(PrView::NoPr, None);
        assert_eq!(state.target.as_ref().unwrap().base_ref, None);
    }

    #[test]
    fn conflicting_means_an_open_pr_github_cannot_merge() {
        let mut p = pr(PrState::Open);
        assert!(!is_conflicting(&p));
        p.mergeable = Mergeable::Conflicting;
        assert!(is_conflicting(&p));
        p.mergeable = Mergeable::Unknown;
        p.merge_state = MergeState::Dirty;
        assert!(is_conflicting(&p));
        let mut closed = pr(PrState::Closed);
        closed.mergeable = Mergeable::Conflicting;
        assert!(!is_conflicting(&closed));
        let mut draft = pr(PrState::Draft);
        draft.merge_state = MergeState::Dirty;
        assert!(is_conflicting(&draft));
    }

    #[test]
    fn conflict_base_ref_follows_the_prs_base_branch() {
        let mut t = target(Some("main"));
        assert_eq!(conflict_base_ref(&t, "main").as_deref(), Some("origin/main"));
        assert_eq!(conflict_base_ref(&t, "").as_deref(), Some("origin/main"));
        assert_eq!(conflict_base_ref(&t, "release").as_deref(), Some("origin/release"));
        t.base_remote = None;
        assert_eq!(conflict_base_ref(&t, "release"), None);
        t.base_remote = Some("upstream".into());
        assert_eq!(conflict_base_ref(&t, "dev").as_deref(), Some("upstream/dev"));
    }

    #[test]
    fn rerun_and_auto_merge_actions_compare() {
        assert_eq!(PrAction::Rerun(vec![RerunCall::Run(1)]), PrAction::Rerun(vec![RerunCall::Run(1)]));
        assert_ne!(PrAction::EnableAutoMerge(MergeMethod::Squash), PrAction::DisableAutoMerge);
    }
}
