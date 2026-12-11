//! Shared GitHub Issues store. One GPUI entity owned by `AppView` keeps the issues of the
//! repository the selected worktree belongs to: the query and the list, the cached details of the
//! issues that were opened, and the running changes. The Issues tab only draws what is here.
//!
//! Everything goes through the user's own `gh` CLI (`sich_git::forge`); Sich never reads or stores
//! GitHub credentials. All rules (merging pages, polling, invalidation after a change) live in the
//! pure `state` module; this file runs the `gh` calls on a background executor and feeds the
//! results in.

pub(crate) mod agent;
mod state;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::{AppContext as _, Context, EventEmitter, Task};
use sich_git::forge::{GitHub, IssueDetails, NewIssue, RemoteRepo, issue_agent_line, issue_report};

pub(crate) use state::{
    Due, LoadError, Op, PAGE_SIZE, Query, RepoKey, RepoState, Side, Sources, ViewMode, repo_key,
};

use crate::i18n::{Tr, tr};
use crate::settings;

/// How often the store checks whether a refresh is due.
const TICK: Duration = Duration::from_secs(5);

/// The repository the tab shows and a worktree to run `gh` in.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct IssuesCtx {
    pub worktree: PathBuf,
    pub repo: RemoteRepo,
}

impl IssuesCtx {
    fn key(&self) -> RepoKey {
        repo_key(&self.repo)
    }

    fn github(&self) -> GitHub {
        GitHub::new(self.worktree.clone(), self.repo.clone())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentMode {
    /// Paste one line into the agent terminal of the worktree.
    Paste,
    /// A new worktree with Claude started on the issue.
    Worktree,
}

pub(crate) enum IssuesEvent {
    /// Text for the user's agent terminal in `worktree`: pasted without Enter.
    Paste { worktree: PathBuf, text: String },
    /// The report is written: create a worktree for the issue and start Claude with `line`.
    Worktree { worktree: PathBuf, number: u64, title: String, line: String },
}

/// Called on the store's context when an asynchronous request finishes.
pub(crate) type Done<T> = Box<dyn FnOnce(Result<T, String>, &mut Context<IssuesStore>)>;

#[derive(Default)]
pub(crate) struct IssuesStore {
    repos: HashMap<RepoKey, RepoState>,
    ctx: Option<IssuesCtx>,
    /// The worktree `ctx` was made for.
    worktree: Option<PathBuf>,
    /// The upstream and fork repositories and which of them the tab shows.
    sources: Sources,
    /// The Issues tab is on screen.
    visible: bool,
    /// The window is focused and not hidden in the tray.
    active: bool,
    timer: Option<Task<()>>,
}

impl EventEmitter<IssuesEvent> for IssuesStore {}

/// Why preparing the agent hand-off failed.
enum AgentError {
    Fetch(String),
    Write(String),
}

impl IssuesStore {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    // ---- reads ---------------------------------------------------------------------------------

    pub(crate) fn ctx(&self) -> Option<&IssuesCtx> {
        self.ctx.as_ref()
    }

    /// State of the repository the tab shows.
    pub(crate) fn state(&self) -> Option<&RepoState> {
        self.repos.get(&self.ctx.as_ref()?.key())
    }

    fn state_mut(&mut self, key: &str) -> &mut RepoState {
        self.repos.entry(key.to_owned()).or_default()
    }

    // ---- inputs from the app --------------------------------------------------------------------

    /// The repositories the switcher offers (upstream first) and the one shown.
    pub(crate) fn offered(&self) -> (Vec<(Side, RemoteRepo)>, Side) {
        (self.sources.offered(), self.sources.side())
    }

    fn is_shown(&self) -> bool {
        self.ctx.is_some() && self.visible && self.active
    }

    /// What the tab shows right now: the worktree to run `gh` in, its base repository and the
    /// fork it is pushed to (when that is another repository). Cheap and idempotent: the app
    /// calls it every frame.
    pub(crate) fn set_context(
        &mut self,
        worktree: Option<PathBuf>,
        base: Option<RemoteRepo>,
        fork: Option<RemoteRepo>,
        visible: bool,
        active: bool,
        cx: &mut Context<Self>,
    ) {
        let was_shown = self.is_shown();
        let changed = self.sources.set(base, fork) | (self.worktree != worktree);
        if !changed && self.visible == visible && self.active == active {
            return;
        }
        self.worktree = worktree;
        self.visible = visible;
        self.active = active;
        self.check_fork(cx);
        self.apply_context(was_shown, cx);
    }

    /// The user picked the upstream or the fork. The other repository's state is kept as it was.
    pub(crate) fn set_side(&mut self, side: Side, cx: &mut Context<Self>) {
        let was_shown = self.is_shown();
        if self.sources.choose(side) {
            self.apply_context(was_shown, cx);
        }
    }

    /// Asks (once per fork) whether the fork has issues; the switcher shows the fork after that.
    fn check_fork(&mut self, cx: &mut Context<Self>) {
        let (Some(dir), Some(fork)) = (self.worktree.clone(), self.sources.begin_fork_check()) else { return };
        let asked = fork.clone();
        let job = cx.background_spawn(async move { GitHub::new(dir, asked).has_issues_enabled() });
        cx.spawn(async move |store, cx| {
            let enabled = job.await;
            let _ = store.update(cx, |store, cx| {
                let was_shown = store.is_shown();
                store.sources.finish_fork_check(&fork, enabled);
                store.apply_context(was_shown, cx);
            });
        })
        .detach();
    }

    /// Recomputes what is shown from the worktree and the chosen repository; polls when it just
    /// became visible or the repository changed.
    fn apply_context(&mut self, was_shown: bool, cx: &mut Context<Self>) {
        let was_key = self.ctx.as_ref().map(IssuesCtx::key);
        self.ctx = self
            .worktree
            .clone()
            .zip(self.sources.repo())
            .map(|(worktree, repo)| IssuesCtx { worktree, repo });
        let now_key = self.ctx.as_ref().map(IssuesCtx::key);
        if let Some(key) = &now_key {
            self.state_mut(key);
        }
        if self.is_shown() {
            self.ensure_timer(cx);
            if !was_shown || was_key != now_key {
                self.poll(Due::Activation, cx);
            }
        }
        cx.notify();
    }

    fn ensure_timer(&mut self, cx: &mut Context<Self>) {
        if self.timer.is_some() {
            return;
        }
        self.timer = Some(cx.spawn(async move |store, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if store.update(cx, |store, cx| store.poll(Due::Poll, cx)).is_err() {
                    break;
                }
            }
        }));
    }

    /// Starts whatever is due for the visible repository: the first page of the list and, while an
    /// issue is open, its details.
    fn poll(&mut self, due: Due, cx: &mut Context<Self>) {
        if !(self.visible && self.active) {
            return;
        }
        let Some(ctx) = self.ctx.clone() else { return };
        let now = Instant::now();
        let Some(state) = self.repos.get(&ctx.key()) else { return };
        let list_due = state.list.due(now, due);
        let details_due = match state.view {
            ViewMode::Details(number) => {
                state.details.get(&number).is_none_or(|slot| slot.due(now, due)).then_some(number)
            }
            ViewMode::List => None,
        };
        if list_due {
            self.start_refresh(&ctx, cx);
        }
        if let Some(number) = details_due {
            self.fetch_details(&ctx, number, cx);
        }
    }

    // ---- list -----------------------------------------------------------------------------------

    fn start_refresh(&mut self, ctx: &IssuesCtx, cx: &mut Context<Self>) {
        let key = ctx.key();
        let state = self.state_mut(&key);
        let Some(generation) = state.list.begin_refresh(Instant::now()) else { return };
        let query = state.query.clone();
        let (dir, repo) = (ctx.worktree.clone(), ctx.repo.clone());
        let job = cx.background_spawn(async move {
            GitHub::new(dir, repo)
                .search_issues(&query.text, query.state, query.sort, None, PAGE_SIZE)
                .map_err(|error| LoadError::from_forge(&error))
        });
        cx.spawn(async move |store, cx| {
            let result = job.await;
            let _ = store.update(cx, |store, cx| {
                store.state_mut(&key).list.apply_first(generation, result);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Manual refresh of the list (and of the open issue).
    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(ctx) = self.ctx.clone() else { return };
        self.start_refresh(&ctx, cx);
        if let Some(ViewMode::Details(number)) = self.state().map(|state| state.view) {
            self.fetch_details(&ctx, number, cx);
        }
    }

    /// A new search; the list restarts from the first page.
    pub(crate) fn set_query(&mut self, query: Query, cx: &mut Context<Self>) {
        let Some(ctx) = self.ctx.clone() else { return };
        if self.state_mut(&ctx.key()).set_query(query) {
            self.start_refresh(&ctx, cx);
            cx.notify();
        }
    }

    pub(crate) fn load_more(&mut self, cx: &mut Context<Self>) {
        let Some(ctx) = self.ctx.clone() else { return };
        let key = ctx.key();
        let Some((generation, cursor)) = self.state_mut(&key).list.begin_more() else { return };
        let query = self.state_mut(&key).query.clone();
        let (dir, repo) = (ctx.worktree.clone(), ctx.repo.clone());
        let after = cursor.clone();
        let job = cx.background_spawn(async move {
            GitHub::new(dir, repo)
                .search_issues(&query.text, query.state, query.sort, Some(&after), PAGE_SIZE)
                .map_err(|error| LoadError::from_forge(&error))
        });
        cx.spawn(async move |store, cx| {
            let result = job.await;
            let _ = store.update(cx, |store, cx| {
                store.state_mut(&key).list.apply_more(generation, &cursor, result);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    // ---- details --------------------------------------------------------------------------------

    pub(crate) fn open_details(&mut self, number: u64, cx: &mut Context<Self>) {
        let Some(ctx) = self.ctx.clone() else { return };
        let key = ctx.key();
        let state = self.state_mut(&key);
        state.open_details(number);
        let due = state.details.entry(number).or_default().due(Instant::now(), Due::Activation);
        if due {
            self.fetch_details(&ctx, number, cx);
        }
        cx.notify();
    }

    pub(crate) fn back(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.ctx.as_ref().map(IssuesCtx::key) else { return };
        self.state_mut(&key).back();
        cx.notify();
    }

    fn fetch_details(&mut self, ctx: &IssuesCtx, number: u64, cx: &mut Context<Self>) {
        let key = ctx.key();
        let generation = self.state_mut(&key).details.entry(number).or_default().begin_fetch(Instant::now());
        let (dir, repo) = (ctx.worktree.clone(), ctx.repo.clone());
        let job = cx.background_spawn(async move {
            GitHub::new(dir, repo).issue_details(number).map_err(|error| LoadError::from_forge(&error))
        });
        cx.spawn(async move |store, cx| {
            let result = job.await;
            let _ = store.update(cx, |store, cx| store.details_fetched(&key, number, generation, result, cx));
        })
        .detach();
        cx.notify();
    }

    fn details_fetched(
        &mut self,
        key: &str,
        number: u64,
        generation: u64,
        result: Result<IssueDetails, LoadError>,
        cx: &mut Context<Self>,
    ) {
        let state = self.state_mut(key);
        let applied = state.details.entry(number).or_default().finish_fetch(generation, result);
        if applied {
            // The row of the list follows what the details just said (state, labels, count).
            let summary = state.details.get(&number).and_then(|slot| slot.data.as_ref()).map(|d| d.summary.clone());
            if let Some(summary) = summary {
                state.list.update_summary(&summary);
            }
        }
        cx.notify();
    }

    // ---- changes --------------------------------------------------------------------------------

    /// Sends `op` for issue `number`; `done` runs when it finished. `false` (and nothing runs)
    /// while another change is in progress. The details and the list are read again afterwards,
    /// whatever the outcome.
    pub(crate) fn run_op(&mut self, number: u64, op: Op, done: Option<Done<()>>, cx: &mut Context<Self>) -> bool {
        let Some(ctx) = self.ctx.clone() else { return false };
        let key = ctx.key();
        let state = self.state_mut(&key);
        if !state.begin_op(number) {
            return false;
        }
        if let Op::React { subject, kind, add } = &op
            && let Some(details) = state.details.get_mut(&number).and_then(|slot| slot.data.as_mut())
        {
            state::apply_reaction(details, subject, *kind, *add);
        }
        let changes_list = op.changes_list();
        let github_ctx = ctx.clone();
        let job = cx.background_spawn(async move {
            op.run(&github_ctx.github(), number).map_err(|error| error.to_string())
        });
        cx.spawn(async move |store, cx| {
            let result = job.await;
            let _ = store.update(cx, |store, cx| {
                store.state_mut(&key).finish_op(number, &result, changes_list);
                store.fetch_details(&ctx, number, cx);
                if changes_list {
                    store.start_refresh(&ctx, cx);
                }
                if let Some(done) = done {
                    done(result, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
        true
    }

    /// Deletes issue `number` for good. Not an `Op`: the details are gone afterwards, so they must
    /// not be fetched again. On success the issue is forgotten and the list refreshed; a failure
    /// goes to `done`.
    pub(crate) fn delete_issue(&mut self, number: u64, done: Done<()>, cx: &mut Context<Self>) {
        let Some(ctx) = self.ctx.clone() else {
            done(Err("No repository".to_owned()), cx);
            return;
        };
        let key = ctx.key();
        if !self.state_mut(&key).begin_op(number) {
            done(Err(String::new()), cx);
            return;
        }
        let github_ctx = ctx.clone();
        let job = cx.background_spawn(async move {
            github_ctx.github().delete_issue(number).map_err(|error| error.to_string())
        });
        cx.spawn(async move |store, cx| {
            let result = job.await;
            let _ = store.update(cx, |store, cx| {
                let state = store.state_mut(&key);
                state.finish_op(number, &result, false);
                if result.is_ok() {
                    state.forget_issue(number);
                    state.list.mark_stale();
                    store.start_refresh(&ctx, cx);
                }
                done(result, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Creates an issue; on success the list is refreshed and the new issue is opened.
    pub(crate) fn create_issue(&mut self, new: NewIssue, done: Done<u64>, cx: &mut Context<Self>) {
        let Some(ctx) = self.ctx.clone() else {
            done(Err("No repository".to_owned()), cx);
            return;
        };
        let github_ctx = ctx.clone();
        let job = cx.background_spawn(async move {
            github_ctx.github().create_issue(&new).map_err(|error| error.to_string())
        });
        cx.spawn(async move |store, cx| {
            let result = job.await;
            let _ = store.update(cx, |store, cx| {
                if let Ok(number) = &result {
                    let state = store.state_mut(&ctx.key());
                    state.list.mark_stale();
                    store.start_refresh(&ctx, cx);
                    store.open_details(*number, cx);
                }
                done(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Uploads a local image to GitHub and hands back its markdown-ready URL.
    pub(crate) fn upload_image(&mut self, path: PathBuf, done: Done<String>, cx: &mut Context<Self>) {
        let Some(ctx) = self.ctx.clone() else {
            done(Err("No repository".to_owned()), cx);
            return;
        };
        let job = cx.background_spawn(async move {
            ctx.github().upload_issue_image(&path).map_err(|error| error.to_string())
        });
        cx.spawn(async move |store, cx| {
            let result = job.await;
            let _ = store.update(cx, |_, cx| done(result, cx));
        })
        .detach();
    }

    /// Shows `message` in the details view (e.g. "no agent terminal").
    pub(crate) fn report_error(&mut self, message: String, cx: &mut Context<Self>) {
        let Some(key) = self.ctx.as_ref().map(IssuesCtx::key) else { return };
        self.state_mut(&key).action_error = Some(message);
        cx.notify();
    }

    pub(crate) fn dismiss_error(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.ctx.as_ref().map(IssuesCtx::key) else { return };
        self.state_mut(&key).action_error = None;
        cx.notify();
    }

    // ---- send to agent --------------------------------------------------------------------------

    /// Writes the report of issue `number` (fetching the details when they are not cached) and
    /// emits `IssuesEvent` for the app to deliver it to an agent.
    pub(crate) fn send_to_agent(&mut self, number: u64, mode: AgentMode, cx: &mut Context<Self>) {
        let Some(ctx) = self.ctx.clone() else { return };
        let key = ctx.key();
        let state = self.state_mut(&key);
        if !state.begin_send(number) {
            return;
        }
        let cached = state.details.get(&number).and_then(|slot| slot.data.clone());
        let job_ctx = ctx.clone();
        let job = cx.background_spawn(async move {
            let details = match cached {
                Some(details) => details,
                None => job_ctx.github().issue_details(number).map_err(|error| AgentError::Fetch(error.to_string()))?,
            };
            let dir = crate::pr_store::agent_prompts_dir()
                .ok_or_else(|| AgentError::Write("no local data directory".to_owned()))?;
            let report = issue_report(&details, &job_ctx.repo);
            let path = agent::write_report(&dir, &job_ctx.repo, number, &report).map_err(AgentError::Write)?;
            let title = details.summary.title.clone();
            Ok((issue_agent_line(number, &title, &path), title))
        });
        cx.spawn(async move |store, cx| {
            let result = job.await;
            let _ = store.update(cx, |store, cx| {
                let lang = settings::language(cx);
                let mut failure = None;
                match result {
                    Ok((line, title)) => match mode {
                        AgentMode::Paste => cx.emit(IssuesEvent::Paste { worktree: ctx.worktree.clone(), text: line }),
                        AgentMode::Worktree => cx.emit(IssuesEvent::Worktree {
                            worktree: ctx.worktree.clone(),
                            number,
                            title,
                            line,
                        }),
                    },
                    Err(error) => {
                        failure = Some(match error {
                            AgentError::Fetch(message) => message,
                            AgentError::Write(message) => {
                                tr(lang, Tr::IssuesAgentWriteFailed).replace("{error}", &message)
                            }
                        });
                    }
                }
                store.state_mut(&key).finish_send(failure);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}
