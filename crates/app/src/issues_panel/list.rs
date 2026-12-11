//! The list view of the Issues tab: search, filters, sort and the rows.

use gpui_kit::assets::IconName as Ic;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, Hsla, InteractiveElement as _, IntoElement as _, MouseButton, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, div, px, rgb,
};
use sich_git::forge::{IssueLabel, IssueSort, IssueStateFilter, IssueSummary};

use super::format::{self, StateKind};
use super::{IssuesPanel, error_notice, muted_line, send_menu, tool_button};
use crate::i18n::{Language, Tr, tr};
use crate::issues_store::{IssuesCtx, LoadError, RepoState, Side};
use crate::sidebar::now_unix_ms;

const SORTS: [(IssueSort, Tr); 5] = [
    (IssueSort::Updated, Tr::IssuesSortUpdated),
    (IssueSort::Created, Tr::IssuesSortCreated),
    (IssueSort::OldestCreated, Tr::IssuesSortOldest),
    (IssueSort::Comments, Tr::IssuesSortComments),
    (IssueSort::Reactions, Tr::IssuesSortReactions),
];

const FILTERS: [(IssueStateFilter, Tr); 3] = [
    (IssueStateFilter::Open, Tr::IssuesFilterOpen),
    (IssueStateFilter::Closed, Tr::IssuesFilterClosed),
    (IssueStateFilter::All, Tr::IssuesFilterAll),
];

/// Purple GitHub uses for completed issues and merged pull requests.
pub(super) const PURPLE: u32 = 0x8250df;

/// Colour and icon of an issue state.
pub(super) fn state_look(kind: StateKind, theme: &gpui_kit::component::Theme) -> (Ic, Hsla) {
    match kind {
        StateKind::Open => (Ic::CircleDot, theme.green),
        StateKind::Completed => (Ic::CircleCheck, rgb(PURPLE).into()),
        StateKind::NotPlanned => (Ic::CircleSlash, theme.muted_foreground),
    }
}

/// A label as a pill: its own colour as the background, black or white text on it.
pub(super) fn label_pill(label: &IssueLabel) -> gpui_kit::Div {
    let text = if format::label_text_is_dark(&label.color) { rgb(0x000000) } else { rgb(0xffffff) };
    div()
        .flex_shrink_0()
        .px_1p5()
        .rounded_full()
        .bg(Hsla::from(rgb(format::label_rgb(&label.color))))
        .text_color(Hsla::from(text))
        .text_size(px(10.))
        .child(label.name.clone())
}

impl IssuesPanel {
    pub(super) fn list_view(&self, ctx: &IssuesCtx, state: &RepoState, lang: Language, cx: &Context<Self>) -> AnyElement {
        let list = &state.list;
        let blocking = list.items.is_empty().then_some(list.error.as_ref()).flatten();
        let content: AnyElement = match blocking {
            Some(LoadError::GhMissing) => self.gh_problem(true, lang, cx),
            Some(LoadError::NotAuthenticated) => self.gh_problem(false, lang, cx),
            Some(LoadError::Failed(message)) => self.failure(message, lang, cx),
            None if !list.loaded => muted_line(tr(lang, Tr::IssuesLoading), cx),
            None if list.items.is_empty() => muted_line(tr(lang, Tr::IssuesEmpty), cx),
            None => self.rows(ctx, state, lang, cx),
        };
        let banner = (!list.items.is_empty())
            .then_some(list.error.as_ref())
            .flatten()
            .map(|error| self.failure(&error.message(), lang, cx));
        v_flex()
            .size_full()
            .min_h_0()
            .child(self.toolbar(state, lang, cx))
            .children(banner)
            .children(error_notice(state, lang, cx).map(|notice| notice.px_2().py_1()))
            .child(
                div()
                    .id("issues-list-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scroll()
                    .child(content),
            )
            .into_any_element()
    }

    fn toolbar(&self, state: &RepoState, lang: Language, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let query = &state.query;
        let search = self.search().map(|input| div().flex_1().min_w_0().child(Input::new(input).small()));
        let new_issue = Button::new("issues-new")
            .primary()
            .xsmall()
            .icon(Icon::new(Ic::Plus))
            .label(tr(lang, Tr::IssuesNew))
            .on_click(cx.listener(|this, _, window, cx| this.open_new_issue(window, cx)));
        let top = h_flex()
            .gap_1()
            .items_center()
            .child(search.unwrap_or_else(|| div().flex_1()))
            .child(
                tool_button("issues-refresh", Ic::RefreshCw, tr(lang, Tr::Refresh))
                    .loading(state.list.refreshing)
                    .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |store, cx| store.refresh(cx)))),
            )
            .child(new_issue);

        let segments = h_flex().gap_0p5().children(FILTERS.into_iter().enumerate().map(|(index, (filter, label))| {
            Button::new(("issues-filter", index))
                .ghost()
                .xsmall()
                .label(tr(lang, label))
                .selected(query.state == filter)
                .on_click(cx.listener(move |this, _, _, cx| this.set_state_filter(filter, cx)))
        }));
        let current_sort = query.sort;
        let panel = cx.weak_entity();
        let sort_label = SORTS
            .iter()
            .find(|(sort, _)| *sort == current_sort)
            .map_or(Tr::IssuesSortUpdated, |(_, label)| *label);
        let sort = Button::new("issues-sort")
            .ghost()
            .xsmall()
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(div().text_size(px(11.)).child(tr(lang, sort_label)))
                    .child(Icon::new(Ic::ChevronDown).size(px(11.))),
            )
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu;
                for (sort, label) in SORTS {
                    let panel = panel.clone();
                    menu = menu.item(PopupMenuItem::new(tr(lang, label)).checked(sort == current_sort).on_click(
                        move |_, _, cx| {
                            let _ = panel.update(cx, |this, cx| this.set_sort(sort, cx));
                        },
                    ));
                }
                menu
            });
        let summary = state.list.loaded.then(|| {
            div()
                .flex_shrink_0()
                .text_size(px(10.5))
                .text_color(theme.muted_foreground)
                .child(tr(lang, Tr::IssuesCount).replace("{n}", &state.list.total.to_string()))
        });
        v_flex()
            .flex_shrink_0()
            .gap_1()
            .p_2()
            .border_b_1()
            .border_color(theme.border)
            .children(self.repo_switcher(lang, cx))
            .child(top)
            .child(h_flex().gap_1().items_center().child(segments).child(div().flex_1()).children(summary).child(sort))
            .into_any_element()
    }

    /// One dropdown `owner/name` when the worktree's fork has issues of its own.
    fn repo_switcher(&self, lang: Language, cx: &Context<Self>) -> Option<AnyElement> {
        let (offered, current) = self.store.read(cx).offered();
        if offered.len() < 2 {
            return None;
        }
        let name_of = |repo: &sich_git::forge::RemoteRepo| format!("{}/{}", repo.owner, repo.name);
        let current_name = offered.iter().find(|(side, _)| *side == current).map(|(_, repo)| name_of(repo))?;
        let (icon, tip) = match current {
            Side::Upstream => (Ic::BookMarked, Tr::IssuesRepoUpstreamTip),
            Side::Fork => (Ic::GitFork, Tr::IssuesRepoForkTip),
        };
        let items: Vec<(Side, String)> = offered
            .iter()
            .map(|(side, repo)| {
                let suffix = match side {
                    Side::Upstream => Tr::IssuesRepoUpstream,
                    Side::Fork => Tr::IssuesRepoFork,
                };
                (*side, format!("{} ({})", name_of(repo), tr(lang, suffix)))
            })
            .collect();
        let panel = cx.weak_entity();
        let button = Button::new("issues-repo")
            .ghost()
            .xsmall()
            .tooltip(tr(lang, tip))
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .min_w_0()
                    .child(Icon::new(icon).size(px(11.)).flex_shrink_0())
                    .child(div().min_w_0().truncate().text_size(px(11.)).child(current_name))
                    .child(Icon::new(Ic::ChevronDown).size(px(11.)).flex_shrink_0()),
            )
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu;
                for (side, label) in &items {
                    let side = *side;
                    let panel = panel.clone();
                    menu = menu.item(PopupMenuItem::new(label.clone()).checked(side == current).on_click(
                        move |_, _, cx| {
                            let _ = panel.update(cx, |this, cx| this.store.update(cx, |store, cx| store.set_side(side, cx)));
                        },
                    ));
                }
                menu
            });
        Some(h_flex().min_w_0().child(button).into_any_element())
    }

    fn rows(&self, ctx: &IssuesCtx, state: &RepoState, lang: Language, cx: &Context<Self>) -> AnyElement {
        let now = now_unix_ms();
        let list = &state.list;
        let more = list.has_next.then(|| {
            h_flex().justify_center().p_2().child(
                Button::new("issues-more")
                    .ghost()
                    .small()
                    .label(tr(lang, if list.loading_more { Tr::DetLoading } else { Tr::IssuesLoadMore }))
                    .loading(list.loading_more)
                    .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |store, cx| store.load_more(cx)))),
            )
        });
        let _ = ctx;
        v_flex()
            .children(list.items.iter().map(|issue| self.row(issue, state, lang, now, cx)))
            .children(more)
            .into_any_element()
    }

    fn row(&self, issue: &IssueSummary, state: &RepoState, lang: Language, now: u64, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (icon, color) = state_look(format::state_kind(issue.state, issue.state_reason), theme);
        let number = issue.number;
        let labels = (!issue.labels.is_empty())
            .then(|| h_flex().flex_wrap().gap_1().children(issue.labels.iter().map(label_pill)));
        let meta = format::meta_line(lang, now, number, &issue.author, &issue.created_at, &issue.updated_at);
        let comments = (issue.comment_count > 0).then(|| {
            h_flex()
                .gap_1()
                .items_center()
                .text_size(px(11.))
                .text_color(theme.muted_foreground)
                .child(Icon::new(Ic::MessageSquare).size(px(12.)))
                .child(issue.comment_count.to_string())
        });
        let assignees = (!issue.assignees.is_empty()).then(|| {
            div()
                .max_w(px(90.))
                .truncate()
                .text_size(px(10.5))
                .text_color(theme.muted_foreground)
                .child(format::compact_logins(&issue.assignees, 2))
        });
        let milestone = issue.milestone.as_ref().map(|title| {
            h_flex()
                .max_w(px(90.))
                .gap_1()
                .items_center()
                .text_size(px(10.5))
                .text_color(theme.muted_foreground)
                .child(Icon::new(Ic::Milestone).size(px(11.)).flex_shrink_0())
                .child(div().min_w_0().truncate().child(title.clone()))
        });
        let panel = cx.weak_entity();
        h_flex()
            .id(("issue-row", number as usize))
            .gap_2()
            .px_2()
            .py_1p5()
            .items_start()
            .cursor_pointer()
            .border_b_1()
            .border_color(theme.border.opacity(0.5))
            .hover(|style| style.bg(theme.list_hover))
            .on_click(cx.listener(move |this, _, window, cx| this.open_issue(number, window, cx)))
            .child(div().pt_0p5().flex_shrink_0().child(Icon::new(icon).size(px(14.)).text_color(color)))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(div().line_clamp(2).text_size(px(12.)).font_weight(gpui_kit::FontWeight::MEDIUM).child(issue.title.clone()))
                    .children(labels)
                    .child(div().truncate().text_size(px(10.5)).text_color(theme.muted_foreground).child(meta)),
            )
            .child(
                v_flex()
                    .flex_shrink_0()
                    .items_end()
                    .gap_0p5()
                    .children(comments)
                    .children(assignees)
                    .children(milestone),
            )
            .child(
                // A click or press here must not reach the row (which would open the issue).
                div()
                    .id(("issue-row-send-wrap", number as usize))
                    .flex_shrink_0()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new(("issue-row-send", number as usize))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Ic::Send).size(px(12.)).text_color(theme.muted_foreground))
                            .tooltip(tr(lang, Tr::PrSendToAgent))
                            .loading(state.sending == Some(number))
                            .disabled(state.busy)
                            .dropdown_menu(move |menu, _, _| send_menu(menu, number, lang, &panel)),
                    ),
            )
            .into_any_element()
    }
}
