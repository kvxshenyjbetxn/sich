//! Pure state of the Issues tab: the query and list of one repository, the cached details of
//! its issues and the transitions between them. No GPUI and no `gh` here, so every rule is
//! unit-tested; `IssuesStore` only feeds results in.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use sich_git::forge::{
    CloseReason, ForgeError, GhExec, GitHub, IssueDetails, IssueEdit, IssuePage, IssueSort, IssueStateFilter,
    IssueSummary, Reaction, ReactionKind, RemoteRepo,
};

/// Issues per request.
pub(crate) const PAGE_SIZE: u32 = 30;
/// The first page is refreshed this often while the tab is on screen.
pub(crate) const POLL_EVERY: Duration = Duration::from_secs(30);
/// Showing the tab again refreshes data older than this.
pub(crate) const ACTIVATION_STALE: Duration = Duration::from_secs(5);

/// Issues are shared by every worktree of a repository.
pub(crate) type RepoKey = String;

pub(crate) fn repo_key(repo: &RemoteRepo) -> RepoKey {
    repo.web_url().to_ascii_lowercase()
}

/// Which repository the tab shows when the worktree belongs to a fork.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Side {
    /// The base repository (the upstream of a fork), the same one the PR tab uses.
    #[default]
    Upstream,
    /// The fork the branch is pushed to.
    Fork,
}

/// The repositories the tab can show for a worktree and the user's choice between them. The
/// choice is remembered per base repository (a project) for the session.
#[derive(Debug, Default)]
pub(crate) struct Sources {
    base: Option<RemoteRepo>,
    fork: Option<RemoteRepo>,
    /// `hasIssuesEnabled` answers by fork key.
    fork_issues: HashMap<RepoKey, bool>,
    /// Forks whose answer is being fetched.
    checking: HashSet<RepoKey>,
    choices: HashMap<RepoKey, Side>,
}

/// What the switcher offers: always the upstream; the fork only when it is another repository
/// that has issues enabled (`fork_issues == Some(true)`; unknown yet counts as not offered).
pub(crate) fn offered_repos(
    base: &RemoteRepo,
    fork: Option<&RemoteRepo>,
    fork_issues: Option<bool>,
) -> Vec<(Side, RemoteRepo)> {
    let mut offered = vec![(Side::Upstream, base.clone())];
    if let Some(fork) = fork.filter(|fork| !fork.same_repo(base))
        && fork_issues == Some(true)
    {
        offered.push((Side::Fork, fork.clone()));
    }
    offered
}

impl Sources {
    /// `true` when the inputs differ from the current ones (and were taken).
    pub(crate) fn set(&mut self, base: Option<RemoteRepo>, fork: Option<RemoteRepo>) -> bool {
        if self.base == base && self.fork == fork {
            return false;
        }
        self.base = base;
        self.fork = fork;
        true
    }

    /// The fork to ask `hasIssuesEnabled` about (once per fork), marking the question as running.
    pub(crate) fn begin_fork_check(&mut self) -> Option<RemoteRepo> {
        let (base, fork) = (self.base.as_ref()?, self.fork.as_ref()?);
        if fork.same_repo(base) {
            return None;
        }
        let key = repo_key(fork);
        if self.fork_issues.contains_key(&key) || self.checking.contains(&key) {
            return None;
        }
        let fork = fork.clone();
        self.checking.insert(key);
        Some(fork)
    }

    pub(crate) fn finish_fork_check(&mut self, fork: &RemoteRepo, enabled: bool) {
        let key = repo_key(fork);
        self.checking.remove(&key);
        self.fork_issues.insert(key, enabled);
    }

    pub(crate) fn offered(&self) -> Vec<(Side, RemoteRepo)> {
        let Some(base) = &self.base else { return Vec::new() };
        let known = self.fork.as_ref().and_then(|fork| self.fork_issues.get(&repo_key(fork)).copied());
        offered_repos(base, self.fork.as_ref(), known)
    }

    /// The side shown: the remembered choice while it is still offered, else the upstream.
    pub(crate) fn side(&self) -> Side {
        let Some(base) = &self.base else { return Side::Upstream };
        let chosen = self.choices.get(&repo_key(base)).copied().unwrap_or_default();
        if self.offered().iter().any(|(side, _)| *side == chosen) { chosen } else { Side::Upstream }
    }

    /// The repository the tab shows.
    pub(crate) fn repo(&self) -> Option<RemoteRepo> {
        let side = self.side();
        self.offered().into_iter().find(|(offered, _)| *offered == side).map(|(_, repo)| repo)
    }

    /// Remembers `side` for this project. `false` when it is not offered or already shown.
    pub(crate) fn choose(&mut self, side: Side) -> bool {
        let Some(base) = &self.base else { return false };
        if side == self.side() || !self.offered().iter().any(|(offered, _)| *offered == side) {
            return false;
        }
        self.choices.insert(repo_key(base), side);
        true
    }
}

/// Why a read failed, in the terms the panel shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LoadError {
    GhMissing,
    NotAuthenticated,
    Failed(String),
}

impl LoadError {
    pub(crate) fn from_forge(error: &ForgeError) -> Self {
        match error {
            ForgeError::GhMissing => Self::GhMissing,
            ForgeError::NotAuthenticated => Self::NotAuthenticated,
            other => Self::Failed(other.to_string()),
        }
    }

    /// `gh` itself is unusable: polling more would only repeat the failure.
    pub(crate) fn gh_unusable(&self) -> bool {
        matches!(self, Self::GhMissing | Self::NotAuthenticated)
    }

    pub(crate) fn message(&self) -> String {
        match self {
            Self::GhMissing => ForgeError::GhMissing.to_string(),
            Self::NotAuthenticated => ForgeError::NotAuthenticated.to_string(),
            Self::Failed(message) => message.clone(),
        }
    }
}

/// Why a refresh is considered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Due {
    /// The periodic tick.
    Poll,
    /// The tab (or the window) just became visible.
    Activation,
}

fn attempt_due(last: Option<Instant>, now: Instant, due: Due, blocked: bool) -> bool {
    let age = last.map(|at| now.saturating_duration_since(at));
    match due {
        Due::Poll => !blocked && age.is_none_or(|age| age >= POLL_EVERY),
        Due::Activation => age.is_none_or(|age| age >= ACTIVATION_STALE),
    }
}

// ---- query and list -----------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Query {
    /// Free text in the full GitHub search syntax.
    pub text: String,
    pub state: IssueStateFilter,
    pub sort: IssueSort,
}

impl Default for Query {
    fn default() -> Self {
        Self { text: String::new(), state: IssueStateFilter::Open, sort: IssueSort::Updated }
    }
}

#[derive(Default)]
pub(crate) struct IssueList {
    pub items: Vec<IssueSummary>,
    pub total: u32,
    pub cursor: Option<String>,
    pub has_next: bool,
    /// A first page has arrived for the current query.
    pub loaded: bool,
    pub refreshing: bool,
    pub loading_more: bool,
    pub error: Option<LoadError>,
    last_attempt: Option<Instant>,
    generation: u64,
}

/// Appends the issues of `more` that are not in `items` yet (matched by number).
pub(crate) fn merge_more(items: &[IssueSummary], more: Vec<IssueSummary>) -> Vec<IssueSummary> {
    let mut merged = items.to_vec();
    for issue in more {
        if !merged.iter().any(|known| known.number == issue.number) {
            merged.push(issue);
        }
    }
    merged
}

/// A refreshed first page replaces the head of the list. Pages loaded further down stay (without
/// the issues the fresh page already has), so "Load more" results do not vanish at every poll.
pub(crate) fn merge_refresh(old: &[IssueSummary], fresh: Vec<IssueSummary>) -> Vec<IssueSummary> {
    if old.len() <= fresh.len() {
        return fresh;
    }
    let tail: Vec<IssueSummary> = old.iter().skip(fresh.len()).cloned().collect();
    let mut merged = fresh;
    for issue in tail {
        if !merged.iter().any(|known| known.number == issue.number) {
            merged.push(issue);
        }
    }
    merged
}

impl IssueList {
    /// A new query: nothing of the old list is valid, results of running requests are dropped.
    pub(crate) fn reset(&mut self) {
        let generation = self.generation + 1;
        *self = Self { generation, ..Self::default() };
    }

    /// Starts a first-page request. `None` while one is already running.
    pub(crate) fn begin_refresh(&mut self, now: Instant) -> Option<u64> {
        if self.refreshing {
            return None;
        }
        self.refreshing = true;
        self.last_attempt = Some(now);
        Some(self.generation)
    }

    /// Starts a next-page request: the generation and the cursor it continues from.
    pub(crate) fn begin_more(&mut self) -> Option<(u64, String)> {
        if self.refreshing || self.loading_more || !self.has_next {
            return None;
        }
        let cursor = self.cursor.clone()?;
        self.loading_more = true;
        Some((self.generation, cursor))
    }

    /// Applies a first-page result. `false` (nothing changed) when the query changed meanwhile.
    pub(crate) fn apply_first(&mut self, generation: u64, result: Result<IssuePage, LoadError>) -> bool {
        if generation != self.generation {
            return false;
        }
        self.refreshing = false;
        match result {
            Ok(page) => {
                let deeper = self.items.len() > page.items.len();
                self.items = merge_refresh(&self.items, page.items);
                self.total = page.total_count;
                if !deeper {
                    self.cursor = page.end_cursor;
                    self.has_next = page.has_next;
                }
                self.loaded = true;
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
        true
    }

    /// Applies a next-page result. Dropped when the query changed or the cursor moved on.
    pub(crate) fn apply_more(&mut self, generation: u64, from: &str, result: Result<IssuePage, LoadError>) -> bool {
        if generation != self.generation || self.cursor.as_deref() != Some(from) {
            return false;
        }
        self.loading_more = false;
        match result {
            Ok(page) => {
                self.items = merge_more(&self.items, page.items);
                self.total = page.total_count;
                self.cursor = page.end_cursor;
                self.has_next = page.has_next;
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
        true
    }

    /// Replaces the entry of `summary` (e.g. after the details were refetched).
    /// Drops a deleted issue from the rows; the total follows when the row was there.
    pub(crate) fn forget(&mut self, number: u64) {
        let before = self.items.len();
        self.items.retain(|item| item.number != number);
        if self.items.len() < before {
            self.total = self.total.saturating_sub(1);
        }
    }

    pub(crate) fn update_summary(&mut self, summary: &IssueSummary) {
        if let Some(slot) = self.items.iter_mut().find(|item| item.number == summary.number) {
            *slot = summary.clone();
        }
    }

    /// The next poll or activation reads again.
    pub(crate) fn mark_stale(&mut self) {
        self.last_attempt = None;
    }

    pub(crate) fn due(&self, now: Instant, due: Due) -> bool {
        let blocked = self.error.as_ref().is_some_and(LoadError::gh_unusable);
        !self.refreshing && attempt_due(self.last_attempt, now, due, blocked)
    }
}

// ---- details --------------------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct DetailsSlot {
    pub data: Option<IssueDetails>,
    pub loading: bool,
    pub error: Option<LoadError>,
    last_attempt: Option<Instant>,
    generation: u64,
}

impl DetailsSlot {
    pub(crate) fn begin_fetch(&mut self, now: Instant) -> u64 {
        self.generation += 1;
        self.loading = true;
        self.last_attempt = Some(now);
        self.generation
    }

    /// Drops the result of a running fetch (a local change made it stale).
    pub(crate) fn invalidate(&mut self) {
        self.generation += 1;
        self.loading = false;
    }

    /// `false` for a result that is no longer wanted.
    pub(crate) fn finish_fetch(&mut self, generation: u64, result: Result<IssueDetails, LoadError>) -> bool {
        if generation != self.generation {
            return false;
        }
        self.loading = false;
        match result {
            Ok(details) => {
                self.data = Some(details);
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
        true
    }

    pub(crate) fn mark_stale(&mut self) {
        self.last_attempt = None;
    }

    pub(crate) fn due(&self, now: Instant, due: Due) -> bool {
        let blocked = self.error.as_ref().is_some_and(LoadError::gh_unusable);
        !self.loading && attempt_due(self.last_attempt, now, due, blocked)
    }
}

/// Sets the viewer's reaction locally (an optimistic update; the details are refetched after).
pub(crate) fn set_reaction_local(reactions: &mut Vec<Reaction>, kind: ReactionKind, add: bool) {
    let existing = reactions.iter().position(|reaction| reaction.content == kind);
    match (existing, add) {
        (Some(i), true) if !reactions[i].viewer_has => {
            reactions[i].viewer_has = true;
            reactions[i].count += 1;
        }
        (None, true) => reactions.push(Reaction { content: kind, count: 1, viewer_has: true }),
        (Some(i), false) => {
            if reactions[i].viewer_has {
                reactions[i].viewer_has = false;
                reactions[i].count = reactions[i].count.saturating_sub(1);
            }
            if reactions[i].count == 0 {
                reactions.remove(i);
            }
        }
        _ => {}
    }
}

/// Applies a reaction to the issue or to one of its comments (`subject` is a node id).
pub(crate) fn apply_reaction(details: &mut IssueDetails, subject: &str, kind: ReactionKind, add: bool) -> bool {
    if details.id == subject {
        set_reaction_local(&mut details.reactions, kind, add);
        return true;
    }
    match details.comments.iter_mut().find(|comment| comment.id == subject) {
        Some(comment) => {
            set_reaction_local(&mut comment.reactions, kind, add);
            true
        }
        None => false,
    }
}

// ---- mutations ------------------------------------------------------------------------------------

/// One change sent to GitHub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    Comment(String),
    Close { reason: CloseReason, comment: Option<String> },
    Reopen,
    EditText { title: String, body: String },
    Edit(IssueEdit),
    UpdateComment { id: String, body: String },
    DeleteComment { id: String },
    React { subject: String, kind: ReactionKind, add: bool },
}

impl Op {
    /// Whether the list row (state, title, labels, comment count...) can change.
    pub(crate) fn changes_list(&self) -> bool {
        !matches!(self, Self::UpdateComment { .. } | Self::React { .. })
    }

    pub(crate) fn run<E: GhExec>(&self, gh: &GitHub<E>, number: u64) -> Result<(), ForgeError> {
        match self {
            Self::Comment(body) => gh.comment_issue(number, body),
            Self::Close { reason, comment } => gh.close_issue(number, *reason, comment.as_deref()),
            Self::Reopen => gh.reopen_issue(number),
            Self::EditText { title, body } => gh.edit_issue(
                number,
                &IssueEdit { title: Some(title.clone()), body: Some(body.clone()), ..IssueEdit::default() },
            ),
            Self::Edit(edit) => gh.edit_issue(number, edit),
            Self::UpdateComment { id, body } => gh.update_issue_comment(id, body),
            Self::DeleteComment { id } => gh.remove_issue_comment(id),
            Self::React { subject, kind, add } => gh.toggle_issue_reaction(subject, *kind, *add),
        }
    }
}

// ---- one repository -------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ViewMode {
    #[default]
    List,
    Details(u64),
}

#[derive(Default)]
pub(crate) struct RepoState {
    pub query: Query,
    pub list: IssueList,
    pub view: ViewMode,
    pub details: HashMap<u64, DetailsSlot>,
    /// A change is running; the composer and the actions are disabled.
    pub busy: bool,
    /// The issue being sent to an agent (shown as a spinner on its list row); implies `busy`.
    pub sending: Option<u64>,
    pub action_error: Option<String>,
}

impl RepoState {
    /// Applies a new query. `true` when it differs: the list restarts from the first page.
    pub(crate) fn set_query(&mut self, mut query: Query) -> bool {
        query.text = query.text.trim().to_owned();
        if query == self.query {
            return false;
        }
        self.query = query;
        self.list.reset();
        true
    }

    pub(crate) fn open_details(&mut self, number: u64) {
        self.view = ViewMode::Details(number);
        self.action_error = None;
    }

    pub(crate) fn back(&mut self) {
        self.view = ViewMode::List;
        self.action_error = None;
    }

    /// The open issue and its slot.
    #[cfg(test)]
    pub(crate) fn current(&self) -> Option<(u64, &DetailsSlot)> {
        match self.view {
            ViewMode::Details(number) => Some((number, self.details.get(&number)?)),
            ViewMode::List => None,
        }
    }

    /// Starts a change on `number`. `false` while another one runs.
    pub(crate) fn begin_op(&mut self, number: u64) -> bool {
        if self.busy {
            return false;
        }
        self.busy = true;
        self.action_error = None;
        if let Some(slot) = self.details.get_mut(&number) {
            slot.invalidate();
        }
        true
    }

    /// The issue was deleted on GitHub: forget its row and details, and leave its view.
    pub(crate) fn forget_issue(&mut self, number: u64) {
        self.list.forget(number);
        self.details.remove(&number);
        if self.view == ViewMode::Details(number) {
            self.view = ViewMode::List;
        }
    }

    /// Starts sending issue `number` to an agent. `false` while another action runs.
    pub(crate) fn begin_send(&mut self, number: u64) -> bool {
        if self.busy {
            return false;
        }
        self.busy = true;
        self.sending = Some(number);
        self.action_error = None;
        true
    }

    /// The send finished; a failure is reported through `action_error`.
    pub(crate) fn finish_send(&mut self, error: Option<String>) {
        self.busy = false;
        self.sending = None;
        if error.is_some() {
            self.action_error = error;
        }
    }

    /// A change finished: the cached details and the list are stale in every case (a failed
    /// one may have half-applied, e.g. a comment posted before the close failed).
    pub(crate) fn finish_op(&mut self, number: u64, result: &Result<(), String>, changes_list: bool) {
        self.busy = false;
        self.sending = None;
        self.action_error = result.as_ref().err().cloned();
        if let Some(slot) = self.details.get_mut(&number) {
            slot.mark_stale();
        }
        if changes_list {
            self.list.mark_stale();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Mutex;

    use sich_git::forge::{GhOutput, IssueComment, IssueState};

    use super::*;

    fn issue(number: u64) -> IssueSummary {
        IssueSummary {
            number,
            title: format!("Issue {number}"),
            state: IssueState::Open,
            state_reason: None,
            author: "a".into(),
            labels: Vec::new(),
            assignees: Vec::new(),
            comment_count: 0,
            created_at: String::new(),
            updated_at: String::new(),
            url: String::new(),
            milestone: None,
        }
    }

    fn page(numbers: &[u64], cursor: Option<&str>, total: u32) -> IssuePage {
        IssuePage {
            items: numbers.iter().map(|n| issue(*n)).collect(),
            total_count: total,
            end_cursor: cursor.map(str::to_owned),
            has_next: cursor.is_some(),
        }
    }

    fn numbers(list: &IssueList) -> Vec<u64> {
        list.items.iter().map(|i| i.number).collect()
    }

    fn nums(items: &[IssueSummary]) -> Vec<u64> {
        items.iter().map(|i| i.number).collect()
    }

    fn details(id: &str) -> IssueDetails {
        IssueDetails {
            summary: issue(1),
            id: id.into(),
            body: String::new(),
            body_html: None,
            reactions: Vec::new(),
            comments: vec![IssueComment {
                id: "C1".into(),
                database_id: None,
                author: "b".into(),
                author_association: None,
                body: String::new(),
                body_html: None,
                created_at: String::new(),
                updated_at: String::new(),
                url: String::new(),
                viewer_did_author: false,
                viewer_can_update: false,
                viewer_can_delete: false,
                reactions: Vec::new(),
            }],
            comments_truncated: false,
            linked_prs: Vec::new(),
            milestone: None,
            viewer_can_update: true,
            locked: false,
        }
    }

    #[test]
    fn load_more_appends_and_dedupes_by_number() {
        let mut list = IssueList::default();
        let generation = list.begin_refresh(Instant::now()).unwrap();
        assert!(list.apply_first(generation, Ok(page(&[5, 4, 3], Some("C1"), 6))));
        assert_eq!(numbers(&list), [5, 4, 3]);
        assert!(list.has_next && list.loaded);
        let (generation, cursor) = list.begin_more().unwrap();
        assert_eq!(cursor, "C1");
        assert!(list.begin_more().is_none(), "one request at a time");
        // 3 appears again because the list moved while paging.
        assert!(list.apply_more(generation, &cursor, Ok(page(&[3, 2, 1], None, 6))));
        assert_eq!(numbers(&list), [5, 4, 3, 2, 1]);
        assert!(!list.has_next && list.cursor.is_none());
        assert!(list.begin_more().is_none());
    }

    #[test]
    fn merge_more_keeps_existing_order() {
        let merged = merge_more(&[issue(2), issue(1)], vec![issue(1), issue(0)]);
        assert_eq!(nums(&merged), [2, 1, 0]);
    }

    #[test]
    fn refresh_keeps_loaded_pages_and_replaces_the_head() {
        let old = [issue(9), issue(8), issue(7), issue(6)];
        // 8 closed meanwhile (left the open list), 10 is new.
        let merged = merge_refresh(&old, vec![issue(10), issue(9)]);
        assert_eq!(nums(&merged), [10, 9, 7, 6]);
        // Not deeper than the fresh page: replaced as a whole.
        let merged = merge_refresh(&[issue(9), issue(8)], vec![issue(10), issue(9)]);
        assert_eq!(nums(&merged), [10, 9]);
        // Duplicates between fresh and the kept tail are dropped.
        let merged = merge_refresh(&[issue(3), issue(2), issue(1)], vec![issue(1)]);
        assert_eq!(nums(&merged), [1, 2]);
    }

    #[test]
    fn refresh_after_load_more_keeps_the_deeper_cursor() {
        let mut list = IssueList::default();
        let g = list.begin_refresh(Instant::now()).unwrap();
        list.apply_first(g, Ok(page(&[4, 3], Some("C1"), 4)));
        let (g, cursor) = list.begin_more().unwrap();
        list.apply_more(g, &cursor, Ok(page(&[2, 1], Some("C2"), 4)));
        let g = list.begin_refresh(Instant::now()).unwrap();
        list.apply_first(g, Ok(page(&[4, 3], Some("C1"), 4)));
        assert_eq!(numbers(&list), [4, 3, 2, 1]);
        assert_eq!(list.cursor.as_deref(), Some("C2"));
        assert!(list.has_next);
    }

    #[test]
    fn a_refresh_that_covers_everything_resets_the_cursor() {
        let mut list = IssueList::default();
        let g = list.begin_refresh(Instant::now()).unwrap();
        list.apply_first(g, Ok(page(&[2, 1], Some("C1"), 5)));
        let g = list.begin_refresh(Instant::now()).unwrap();
        list.apply_first(g, Ok(page(&[3, 2], None, 2)));
        assert_eq!(numbers(&list), [3, 2]);
        assert!(!list.has_next && list.cursor.is_none());
        assert_eq!(list.total, 2);
    }

    #[test]
    fn query_change_resets_the_list_and_drops_running_requests() {
        let mut repo = RepoState::default();
        let g = repo.list.begin_refresh(Instant::now()).unwrap();
        repo.list.apply_first(g, Ok(page(&[3, 2], Some("C1"), 9)));
        let (old_gen, cursor) = repo.list.begin_more().unwrap();

        assert!(!repo.set_query(Query::default()), "same query: nothing happens");
        let closed = Query { state: IssueStateFilter::Closed, ..Query::default() };
        assert!(repo.set_query(closed));
        assert!(repo.list.items.is_empty() && repo.list.cursor.is_none() && !repo.list.loaded);
        assert!(!repo.list.loading_more && !repo.list.refreshing);
        // The old load-more answer arrives late and is ignored.
        assert!(!repo.list.apply_more(old_gen, &cursor, Ok(page(&[1], None, 9))));
        assert!(repo.list.items.is_empty());
        // A new first page works with the new generation.
        let g = repo.list.begin_refresh(Instant::now()).unwrap();
        assert!(repo.list.apply_first(g, Ok(page(&[7], None, 1))));
        assert_eq!(numbers(&repo.list), [7]);
    }

    #[test]
    fn stale_first_page_is_ignored() {
        let mut list = IssueList::default();
        let old = list.begin_refresh(Instant::now()).unwrap();
        list.reset();
        let new = list.begin_refresh(Instant::now()).unwrap();
        assert!(!list.apply_first(old, Ok(page(&[1], None, 1))));
        assert!(list.refreshing, "the new request still runs");
        assert!(list.apply_first(new, Ok(page(&[2], None, 1))));
        assert_eq!(numbers(&list), [2]);
    }

    #[test]
    fn query_text_is_trimmed() {
        let mut repo = RepoState::default();
        assert!(repo.set_query(Query { text: "  label:bug ".into(), ..Query::default() }));
        assert_eq!(repo.query.text, "label:bug");
        assert!(!repo.set_query(Query { text: "label:bug".into(), ..Query::default() }));
        let sorted = Query { sort: IssueSort::Comments, ..repo.query.clone() };
        assert!(repo.set_query(sorted));
    }

    #[test]
    fn errors_keep_the_list_and_are_cleared_by_success() {
        let mut list = IssueList::default();
        let g = list.begin_refresh(Instant::now()).unwrap();
        list.apply_first(g, Ok(page(&[1], None, 1)));
        let g = list.begin_refresh(Instant::now()).unwrap();
        list.apply_first(g, Err(LoadError::Failed("boom".into())));
        assert_eq!(numbers(&list), [1]);
        assert_eq!(list.error, Some(LoadError::Failed("boom".into())));
        assert!(!list.refreshing);
        let g = list.begin_refresh(Instant::now()).unwrap();
        list.apply_first(g, Ok(page(&[1], None, 1)));
        assert!(list.error.is_none());
    }

    #[test]
    fn error_mapping() {
        assert_eq!(LoadError::from_forge(&ForgeError::GhMissing), LoadError::GhMissing);
        assert_eq!(LoadError::from_forge(&ForgeError::NotAuthenticated), LoadError::NotAuthenticated);
        assert_eq!(LoadError::from_forge(&ForgeError::TimedOut), LoadError::Failed("GitHub CLI timed out".into()));
        assert_eq!(LoadError::from_forge(&ForgeError::Failed("x".into())), LoadError::Failed("x".into()));
        assert!(LoadError::GhMissing.gh_unusable() && LoadError::NotAuthenticated.gh_unusable());
        assert!(!LoadError::Failed("x".into()).gh_unusable());
        assert!(LoadError::GhMissing.message().contains("gh"));
    }

    #[test]
    fn forget_issue_removes_row_details_and_leaves_its_view() {
        let mut repo = RepoState::default();
        repo.list.items = vec![issue(1), issue(2), issue(3)];
        repo.list.total = 3;
        repo.details.insert(2, DetailsSlot::default());
        repo.details.insert(3, DetailsSlot::default());
        repo.open_details(2);
        repo.forget_issue(2);
        assert_eq!(nums(&repo.list.items), vec![1, 3]);
        assert_eq!(repo.list.total, 2);
        assert!(!repo.details.contains_key(&2) && repo.details.contains_key(&3));
        assert_eq!(repo.view, ViewMode::List);
    }

    #[test]
    fn forget_issue_keeps_other_view_and_unknown_total() {
        let mut repo = RepoState::default();
        repo.list.items = vec![issue(1)];
        repo.list.total = 1;
        repo.open_details(1);
        repo.forget_issue(9);
        assert_eq!(repo.view, ViewMode::Details(1));
        assert_eq!((repo.list.items.len(), repo.list.total), (1, 1), "a row that is not there leaves the total");
        let mut empty = RepoState::default();
        empty.forget_issue(1);
        assert_eq!(empty.list.total, 0);
    }

    #[test]
    fn polling_policy() {
        let now = Instant::now();
        let mut list = IssueList::default();
        assert!(list.due(now, Due::Poll), "never loaded");
        let g = list.begin_refresh(now).unwrap();
        assert!(!list.due(now + Duration::from_secs(600), Due::Poll), "running");
        list.apply_first(g, Ok(page(&[1], None, 1)));
        assert!(!list.due(now + POLL_EVERY - Duration::from_secs(1), Due::Poll));
        assert!(list.due(now + POLL_EVERY, Due::Poll));
        assert!(!list.due(now + Duration::from_secs(4), Due::Activation));
        assert!(list.due(now + ACTIVATION_STALE, Due::Activation));
        list.mark_stale();
        assert!(list.due(now, Due::Poll));
    }

    #[test]
    fn broken_gh_stops_polling_but_not_activation() {
        let now = Instant::now();
        let mut list = IssueList::default();
        let g = list.begin_refresh(now).unwrap();
        list.apply_first(g, Err(LoadError::NotAuthenticated));
        assert!(!list.due(now + Duration::from_secs(3600), Due::Poll));
        assert!(list.due(now + ACTIVATION_STALE, Due::Activation));
        // Other failures retry on the next poll, not on every tick.
        let g = list.begin_refresh(now).unwrap();
        list.apply_first(g, Err(LoadError::Failed("net".into())));
        assert!(list.due(now + POLL_EVERY, Due::Poll));
        assert!(!list.due(now + Duration::from_secs(1), Due::Poll));
    }

    #[test]
    fn details_slot_drops_stale_results() {
        let now = Instant::now();
        let mut slot = DetailsSlot::default();
        assert!(slot.due(now, Due::Poll));
        let old = slot.begin_fetch(now);
        assert!(!slot.due(now + POLL_EVERY, Due::Poll), "loading");
        slot.invalidate();
        assert!(!slot.loading);
        assert!(!slot.finish_fetch(old, Ok(details("I1"))), "a local change made it stale");
        assert!(slot.data.is_none());
        let new = slot.begin_fetch(now);
        assert!(slot.finish_fetch(new, Ok(details("I1"))));
        assert!(slot.data.is_some() && slot.error.is_none());
        let again = slot.begin_fetch(now);
        assert!(slot.finish_fetch(again, Err(LoadError::Failed("x".into()))));
        assert!(slot.data.is_some(), "an error keeps the previous data");
        assert!(slot.error.is_some());
    }

    #[test]
    fn mutation_invalidates_details_and_list() {
        let now = Instant::now();
        let mut repo = RepoState::default();
        let g = repo.list.begin_refresh(now).unwrap();
        repo.list.apply_first(g, Ok(page(&[1], None, 1)));
        repo.open_details(1);
        let slot = repo.details.entry(1).or_default();
        let fetch = slot.begin_fetch(now);
        slot.finish_fetch(fetch, Ok(details("I1")));
        let running = slot.begin_fetch(now);

        assert!(repo.begin_op(1));
        assert!(!repo.begin_op(1), "one change at a time");
        assert!(!repo.details[&1].loading, "the running read is dropped");
        assert!(!repo.details.get_mut(&1).unwrap().finish_fetch(running, Ok(details("OLD"))));

        repo.finish_op(1, &Ok(()), true);
        assert!(!repo.busy && repo.action_error.is_none());
        assert!(repo.details[&1].due(now, Due::Poll), "details are read again");
        assert!(repo.list.due(now, Due::Poll), "the list row is read again");
        // The cached details stay visible meanwhile.
        assert!(repo.details[&1].data.is_some());
    }

    #[test]
    fn send_marks_the_issue_and_clears_on_success() {
        let mut repo = RepoState::default();
        repo.action_error = Some("old".into());
        assert!(repo.begin_send(7));
        assert!(repo.busy);
        assert_eq!(repo.sending, Some(7));
        assert!(repo.action_error.is_none());
        repo.finish_send(None);
        assert!(!repo.busy);
        assert_eq!(repo.sending, None);
        assert!(repo.action_error.is_none());
    }

    #[test]
    fn send_error_is_kept_and_clears_sending() {
        let mut repo = RepoState::default();
        assert!(repo.begin_send(3));
        repo.finish_send(Some("no agent".into()));
        assert!(!repo.busy);
        assert_eq!(repo.sending, None);
        assert_eq!(repo.action_error.as_deref(), Some("no agent"));
    }

    #[test]
    fn send_is_ignored_while_busy() {
        let mut repo = RepoState::default();
        assert!(repo.begin_send(1));
        assert!(!repo.begin_send(2), "one action at a time");
        assert_eq!(repo.sending, Some(1));
        repo.finish_send(None);

        assert!(repo.begin_op(5));
        assert!(!repo.begin_send(2), "a running change blocks sending");
        assert_eq!(repo.sending, None);
        repo.finish_op(5, &Ok(()), false);
        assert!(repo.begin_send(2));
    }

    #[test]
    fn failed_mutation_reports_and_still_invalidates() {
        let now = Instant::now();
        let mut repo = RepoState::default();
        repo.open_details(2);
        repo.details.entry(2).or_default();
        let g = repo.list.begin_refresh(now).unwrap();
        repo.list.apply_first(g, Ok(page(&[2], None, 1)));
        assert!(repo.begin_op(2));
        repo.finish_op(2, &Err("denied".into()), false);
        assert_eq!(repo.action_error.as_deref(), Some("denied"));
        assert!(repo.details[&2].due(now, Due::Poll));
        assert!(!repo.list.due(now, Due::Poll), "a reaction does not touch the list");
        repo.back();
        assert!(repo.action_error.is_none());
        assert_eq!(repo.view, ViewMode::List);
    }

    #[test]
    fn view_modes() {
        let mut repo = RepoState::default();
        assert!(repo.current().is_none());
        repo.open_details(3);
        assert_eq!(repo.view, ViewMode::Details(3));
        assert!(repo.current().is_none(), "no slot yet");
        repo.details.entry(3).or_default();
        assert_eq!(repo.current().map(|(n, _)| n), Some(3));
    }

    #[test]
    fn list_entry_is_updated_in_place() {
        let mut list = IssueList::default();
        let g = list.begin_refresh(Instant::now()).unwrap();
        list.apply_first(g, Ok(page(&[2, 1], None, 2)));
        let mut changed = issue(1);
        changed.title = "New title".into();
        changed.comment_count = 4;
        list.update_summary(&changed);
        list.update_summary(&issue(99));
        assert_eq!(list.items[1].title, "New title");
        assert_eq!(list.items.len(), 2);
    }

    #[test]
    fn reactions_toggle_locally() {
        let mut reactions = Vec::new();
        set_reaction_local(&mut reactions, ReactionKind::Heart, true);
        set_reaction_local(&mut reactions, ReactionKind::Heart, true);
        assert_eq!(reactions, vec![Reaction { content: ReactionKind::Heart, count: 1, viewer_has: true }]);
        reactions.push(Reaction { content: ReactionKind::Eyes, count: 3, viewer_has: false });
        set_reaction_local(&mut reactions, ReactionKind::Eyes, true);
        assert_eq!(reactions[1].count, 4);
        set_reaction_local(&mut reactions, ReactionKind::Eyes, false);
        assert_eq!(reactions[1].count, 3);
        set_reaction_local(&mut reactions, ReactionKind::Heart, false);
        assert_eq!(reactions.len(), 1, "an emptied reaction disappears");
        set_reaction_local(&mut reactions, ReactionKind::Rocket, false);
        assert_eq!(reactions.len(), 1);
    }

    #[test]
    fn reaction_targets_the_issue_or_a_comment() {
        let mut d = details("I1");
        assert!(apply_reaction(&mut d, "I1", ReactionKind::Heart, true));
        assert!(apply_reaction(&mut d, "C1", ReactionKind::Rocket, true));
        assert!(!apply_reaction(&mut d, "nope", ReactionKind::Rocket, true));
        assert_eq!(d.reactions.len(), 1);
        assert_eq!(d.comments[0].reactions[0].content, ReactionKind::Rocket);
    }

    // ---- Op ----

    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<Vec<String>>>,
    }

    impl GhExec for &Fake {
        fn run(&self, _: &Path, args: &[String], _: Duration) -> Result<GhOutput, ForgeError> {
            self.calls.lock().unwrap().push(args.to_vec());
            Ok(GhOutput { code: Some(0), stdout: r#"{"data":{}}"#.into(), stderr: String::new() })
        }
    }

    fn gh(fake: &Fake) -> GitHub<&Fake> {
        GitHub::with_exec(fake, std::path::PathBuf::from("."), RemoteRepo::parse("https://github.com/o/r.git").unwrap())
    }

    #[test]
    fn ops_map_to_the_right_gh_calls() {
        let fake = Fake::default();
        let gh = gh(&fake);
        Op::Close { reason: CloseReason::NotPlanned, comment: Some("why".into()) }.run(&gh, 7).unwrap();
        Op::Reopen.run(&gh, 7).unwrap();
        Op::EditText { title: "T".into(), body: "B".into() }.run(&gh, 7).unwrap();
        Op::React { subject: "I_1".into(), kind: ReactionKind::Heart, add: true }.run(&gh, 7).unwrap();
        Op::DeleteComment { id: "IC_1".into() }.run(&gh, 7).unwrap();
        let calls = fake.calls.lock().unwrap();
        assert_eq!(calls[0][..3], ["issue", "comment", "7"], "the comment goes first");
        assert_eq!(calls[1][..3], ["issue", "close", "7"]);
        assert!(calls[1].contains(&"not planned".to_owned()));
        assert_eq!(calls[2][..3], ["issue", "reopen", "7"]);
        assert_eq!(calls[3][..3], ["issue", "edit", "7"]);
        assert!(calls[3].contains(&"--title=T".to_owned()));
        assert!(calls[4].iter().any(|a| a.contains("addReaction")));
        assert!(calls[5].iter().any(|a| a.contains("deleteIssueComment")));
    }

    #[test]
    fn only_row_relevant_ops_touch_the_list() {
        assert!(Op::Comment("x".into()).changes_list());
        assert!(Op::Reopen.changes_list());
        assert!(Op::Edit(IssueEdit::default()).changes_list());
        assert!(!Op::React { subject: "x".into(), kind: ReactionKind::Eyes, add: true }.changes_list());
        assert!(!Op::UpdateComment { id: "x".into(), body: "y".into() }.changes_list());
        assert!(Op::DeleteComment { id: "x".into() }.changes_list());
    }

    #[test]
    fn repo_keys_ignore_case() {
        let a = RemoteRepo::parse("https://github.com/Foo/Bar.git").unwrap();
        let b = RemoteRepo::parse("git@github.com:foo/bar.git").unwrap();
        assert_eq!(repo_key(&a), repo_key(&b));
    }

    fn repo(owner: &str, name: &str) -> RemoteRepo {
        RemoteRepo::parse(&format!("https://github.com/{owner}/{name}.git")).unwrap()
    }

    #[test]
    fn the_fork_is_offered_only_when_it_differs_and_has_issues() {
        let (up, fork) = (repo("GTNH", "AE2"), repo("kvx", "AE2"));
        let sides = |offered: Vec<(Side, RemoteRepo)>| offered.into_iter().map(|(side, _)| side).collect::<Vec<_>>();
        assert_eq!(sides(offered_repos(&up, None, None)), [Side::Upstream]);
        assert_eq!(sides(offered_repos(&up, Some(&fork), Some(true))), [Side::Upstream, Side::Fork]);
        assert_eq!(sides(offered_repos(&up, Some(&fork), Some(false))), [Side::Upstream]);
        assert_eq!(sides(offered_repos(&up, Some(&fork), None)), [Side::Upstream], "unknown yet");
        assert_eq!(sides(offered_repos(&up, Some(&repo("gtnh", "ae2")), Some(true))), [Side::Upstream], "same repo");
        let offered = offered_repos(&up, Some(&fork), Some(true));
        assert_eq!(offered[0].1, up);
        assert_eq!(offered[1].1, fork);
    }

    fn fork_sources() -> Sources {
        let mut sources = Sources::default();
        assert!(sources.set(Some(repo("GTNH", "AE2")), Some(repo("kvx", "AE2"))));
        sources
    }

    #[test]
    fn upstream_is_the_default_and_the_fork_check_runs_once() {
        let mut sources = fork_sources();
        assert_eq!(sources.side(), Side::Upstream);
        assert_eq!(sources.repo(), Some(repo("GTNH", "AE2")));
        assert!(!sources.choose(Side::Fork), "not offered before the answer");
        let fork = sources.begin_fork_check().expect("asked once");
        assert_eq!(fork, repo("kvx", "AE2"));
        assert_eq!(sources.begin_fork_check(), None, "already running");
        sources.finish_fork_check(&fork, true);
        assert_eq!(sources.begin_fork_check(), None, "answered");
        assert_eq!(sources.offered().len(), 2);
        assert_eq!(sources.side(), Side::Upstream, "still upstream until the user switches");
    }

    #[test]
    fn switching_picks_the_fork_repository_and_is_remembered_per_project() {
        let mut sources = fork_sources();
        let fork = sources.begin_fork_check().unwrap();
        sources.finish_fork_check(&fork, true);
        assert!(sources.choose(Side::Fork));
        assert_eq!(sources.repo(), Some(repo("kvx", "AE2")));
        assert!(!sources.choose(Side::Fork), "already shown");
        // Another worktree of the same project keeps the choice.
        assert!(!sources.set(Some(repo("GTNH", "AE2")), Some(repo("kvx", "AE2"))));
        assert_eq!(sources.side(), Side::Fork);
        // Another project is not affected, and coming back remembers.
        assert!(sources.set(Some(repo("o", "other")), None));
        assert_eq!(sources.repo(), Some(repo("o", "other")));
        assert!(!sources.choose(Side::Fork));
        sources.set(Some(repo("GTNH", "AE2")), Some(repo("kvx", "AE2")));
        assert_eq!(sources.repo(), Some(repo("kvx", "AE2")));
        assert!(sources.choose(Side::Upstream));
        assert_eq!(sources.repo(), Some(repo("GTNH", "AE2")));
    }

    #[test]
    fn a_fork_without_issues_is_never_chosen() {
        let mut sources = fork_sources();
        let fork = sources.begin_fork_check().unwrap();
        sources.finish_fork_check(&fork, false);
        assert_eq!(sources.offered().len(), 1);
        assert!(!sources.choose(Side::Fork));
        assert_eq!(sources.repo(), Some(repo("GTNH", "AE2")));
    }

    #[test]
    fn no_base_means_no_repository() {
        let mut sources = Sources::default();
        assert_eq!(sources.repo(), None);
        assert!(sources.offered().is_empty());
        assert!(!sources.choose(Side::Fork));
        assert_eq!(sources.begin_fork_check(), None);
        // A fork identical to the base never needs a check.
        sources.set(Some(repo("a", "b")), Some(repo("A", "B")));
        assert_eq!(sources.begin_fork_check(), None);
    }

    #[test]
    fn each_repository_has_its_own_list_and_details() {
        // The store keeps one `RepoState` per repository key, so a switch never mixes them.
        assert_ne!(repo_key(&repo("GTNH", "AE2")), repo_key(&repo("kvx", "AE2")));
    }
}
