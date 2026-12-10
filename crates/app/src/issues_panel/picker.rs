//! A filterable list of labels, assignees or milestones of the repository, shown in a dialog
//! (details view) or inline (new issue form).

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    div, px, rgb,
};
use sich_git::forge::{GitHub, RemoteRepo};

pub(super) use crate::git_panel::pr_edit_dialog::Candidate;
use crate::git_panel::pr_edit_dialog::{PickKind, custom_entry, filter_candidates};
use super::format;
use crate::i18n::{Tr, tr};
use crate::settings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Label,
    Assignee,
    Milestone,
}

pub(super) type OnPick = Rc<dyn Fn(Candidate, &mut Window, &mut App)>;

fn cache() -> &'static Mutex<HashMap<String, Vec<Candidate>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Vec<Candidate>>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

fn cache_key(kind: Kind, repo: &RemoteRepo) -> String {
    format!("{kind:?}:{}", repo.gh_repo_arg())
}

/// What the picker offers for free text: milestones must exist, so no custom entry for them.
pub(super) fn custom_for(kind: Kind, query: &str, items: &[Candidate], exclude: &[String]) -> Option<String> {
    let pick = match kind {
        Kind::Label => PickKind::Label,
        Kind::Assignee => PickKind::Assignee,
        Kind::Milestone => return None,
    };
    custom_entry(pick, query, items, exclude)
}

fn load(worktree: PathBuf, repo: RemoteRepo, kind: Kind) -> Result<Vec<Candidate>, String> {
    let key = cache_key(kind, &repo);
    if let Some(items) = cache().lock().ok().and_then(|c| c.get(&key).cloned()) {
        return Ok(items);
    }
    let gh = GitHub::new(worktree, repo);
    let plain = |value: String| Candidate { value, hint: String::new(), color: String::new() };
    let items: Vec<Candidate> = match kind {
        Kind::Label => gh
            .issue_labels()
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|l| Candidate { value: l.name, hint: l.description.unwrap_or_default(), color: l.color })
            .collect(),
        Kind::Assignee => gh.issue_assignees().map_err(|e| e.to_string())?.into_iter().map(plain).collect(),
        Kind::Milestone => gh.issue_milestones().map_err(|e| e.to_string())?.into_iter().map(plain).collect(),
    };
    if let Ok(mut cache) = cache().lock() {
        cache.insert(key, items.clone());
    }
    Ok(items)
}

pub(super) struct PickerView {
    kind: Kind,
    exclude: Vec<String>,
    filter: Entity<InputState>,
    items: Option<Vec<Candidate>>,
    error: Option<String>,
    on_pick: OnPick,
    _subscription: Subscription,
}

impl PickerView {
    pub(super) fn new(
        kind: Kind,
        worktree: PathBuf,
        repo: RemoteRepo,
        exclude: Vec<String>,
        on_pick: OnPick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let lang = settings::language(cx);
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(tr(lang, Tr::DetPickerFilter)));
        let subscription = cx.subscribe_in(&filter, window, |this, _, event, window, cx| match event {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => this.enter(window, cx),
            _ => {}
        });
        let job = cx.background_spawn(async move { load(worktree, repo, kind) });
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(items) => this.items = Some(items),
                    Err(error) => {
                        this.items = Some(Vec::new());
                        this.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        Self { kind, exclude, filter, items: None, error: None, on_pick, _subscription: subscription }
    }

    pub(super) fn filter_handle(&self, cx: &App) -> gpui_kit::FocusHandle {
        self.filter.focus_handle(cx)
    }

    fn query(&self, cx: &App) -> String {
        self.filter.read(cx).value().to_string()
    }

    fn matches(&self, cx: &App) -> Vec<Candidate> {
        filter_candidates(self.items.as_deref().unwrap_or(&[]), &self.query(cx), &self.exclude)
    }

    fn custom(&self, cx: &App) -> Option<String> {
        custom_for(self.kind, &self.query(cx), self.items.as_deref().unwrap_or(&[]), &self.exclude)
    }

    fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choice = self
            .custom(cx)
            .map(|value| Candidate { value, hint: String::new(), color: String::new() })
            .or_else(|| self.matches(cx).into_iter().next());
        if let Some(candidate) = choice {
            (self.on_pick)(candidate, window, cx);
        }
    }
}

impl Render for PickerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = settings::language(cx);
        let theme = cx.theme().clone();
        let matches = self.matches(cx);
        let custom = self.custom(cx);
        let row = |id: String| {
            h_flex()
                .id(SharedString::from(id))
                .h(px(28.))
                .px_2()
                .gap_2()
                .items_center()
                .cursor_pointer()
                .hover(|style| style.bg(theme.list_hover))
        };
        let mut list = v_flex().id("issue-pick-list").max_h(px(260.)).overflow_y_scroll();
        if let Some(value) = custom.clone() {
            let candidate = Candidate { value: value.clone(), hint: String::new(), color: String::new() };
            let on_pick = self.on_pick.clone();
            list = list.child(
                row("issue-pick-custom".to_owned())
                    .on_click(move |_, window, cx| on_pick(candidate.clone(), window, cx))
                    .child(div().min_w_0().truncate().text_size(px(12.)).child(tr(lang, Tr::DetPickerCustom).replace("{name}", &value))),
            );
        }
        for (index, item) in matches.iter().enumerate() {
            let candidate = item.clone();
            let on_pick = self.on_pick.clone();
            let swatch = (!item.color.is_empty())
                .then(|| div().size(px(10.)).flex_shrink_0().rounded_full().bg(Hsla::from(rgb(format::label_rgb(&item.color)))));
            list = list.child(
                row(format!("issue-pick-{index}"))
                    .on_click(move |_, window, cx| on_pick(candidate.clone(), window, cx))
                    .children(swatch)
                    .child(div().min_w_0().truncate().text_size(px(12.)).child(item.value.clone()))
                    .children((!item.hint.is_empty()).then(|| {
                        div().min_w_0().flex_1().truncate().text_size(px(11.)).text_color(theme.muted_foreground).child(item.hint.clone())
                    })),
            );
        }
        let empty = matches.is_empty() && self.items.is_some() && custom.is_none();
        v_flex()
            .gap_2()
            .child(Input::new(&self.filter))
            .when(self.items.is_none(), |node| {
                node.child(div().text_size(px(11.)).text_color(theme.muted_foreground).child(tr(lang, Tr::DetLoading)))
            })
            .child(list)
            .when(empty, |node| {
                node.child(div().text_size(px(11.)).text_color(theme.muted_foreground).child(tr(lang, Tr::DetPickerNoMatches)))
            })
            .children(
                self.error.as_ref().map(|error| div().text_size(px(11.)).text_color(theme.red).line_clamp(3).child(error.clone())),
            )
    }
}

pub(super) fn title_key(kind: Kind) -> Tr {
    match kind {
        Kind::Label => Tr::IssuesPickLabel,
        Kind::Assignee => Tr::IssuesPickAssignee,
        Kind::Milestone => Tr::IssuesPickMilestone,
    }
}

/// Opens the picker in a dialog; `on_pick` is called with the choice (and should close it).
pub(super) fn open_dialog(
    kind: Kind,
    worktree: PathBuf,
    repo: RemoteRepo,
    exclude: Vec<String>,
    on_pick: OnPick,
    window: &mut Window,
    cx: &mut App,
) {
    if window.has_active_dialog(cx) {
        return;
    }
    let view = cx.new(|cx| PickerView::new(kind, worktree, repo, exclude, on_pick, window, cx));
    let focus_first = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        let lang = settings::language(cx);
        if focus_first.replace(false) {
            view.read(cx).filter_handle(cx).focus(window, cx);
        }
        dialog.title(tr(lang, title_key(kind))).w(px(360.)).child(view.clone())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(value: &str) -> Candidate {
        Candidate { value: value.into(), hint: String::new(), color: String::new() }
    }

    #[test]
    fn milestones_never_offer_free_text() {
        assert_eq!(custom_for(Kind::Milestone, "v1", &[], &[]), None);
    }

    #[test]
    fn labels_and_assignees_offer_new_values_but_not_existing_ones() {
        assert_eq!(custom_for(Kind::Label, " bug ", &[], &[]).as_deref(), Some("bug"));
        assert_eq!(custom_for(Kind::Label, "bug", &[cand("Bug")], &[]), None);
        assert_eq!(custom_for(Kind::Assignee, "@alice", &[], &[]).as_deref(), Some("alice"));
        assert_eq!(custom_for(Kind::Assignee, "not a login", &[], &[]), None);
    }

    #[test]
    fn every_kind_has_a_title() {
        for kind in [Kind::Label, Kind::Assignee, Kind::Milestone] {
            assert!(!tr(crate::i18n::Language::En, title_key(kind)).is_empty());
        }
    }
}
