//! The issue view: header, actions, metadata, description and (through `comments` and
//! `composer`) the discussion.

use std::rc::Rc;

use gpui_kit::assets::IconName as Ic;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, Focusable as _, Hsla, InteractiveElement as _,
    IntoElement as _, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, div, px, rgb,
};
use sich_git::forge::{IssueDetails, IssueEdit, LinkedPr};

use super::format;
use super::list::{PURPLE, label_pill, state_look};
use super::picker::{self, Kind};
use super::{IssuesPanel, muted_line, tool_button};
use crate::gh_markdown::{self, GhLinkCtx};
use crate::i18n::{Language, Tr, tr};
use crate::issues_store::{AgentMode, IssuesCtx, LoadError, Op, RepoState};
use crate::sidebar::now_unix_ms;

/// Inline editor of the title and description.
pub(crate) struct TextEdit {
    pub number: u64,
    pub title: Entity<InputState>,
    pub body: Entity<TextareaState>,
    _subscriptions: Vec<Subscription>,
}

impl IssuesPanel {
    pub(super) fn current_number(&self, cx: &gpui_kit::App) -> Option<u64> {
        match self.store.read(cx).state()?.view {
            crate::issues_store::ViewMode::Details(number) => Some(number),
            crate::issues_store::ViewMode::List => None,
        }
    }

    pub(super) fn send_to_agent(&mut self, number: u64, mode: AgentMode, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.send_to_agent(number, mode, cx));
    }

    pub(super) fn apply_edit(&mut self, number: u64, edit: IssueEdit, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.run_op(number, Op::Edit(edit), None, cx));
    }

    fn open_picker(&mut self, ctx: &IssuesCtx, number: u64, kind: Kind, exclude: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let on_pick = Rc::new(move |candidate: super::picker::Candidate, window: &mut Window, cx: &mut gpui_kit::App| {
            gpui_kit::component::WindowExt::close_dialog(window, cx);
            let edit = match kind {
                Kind::Label => IssueEdit { add_labels: vec![candidate.value], ..IssueEdit::default() },
                Kind::Assignee => IssueEdit { add_assignees: vec![candidate.value], ..IssueEdit::default() },
                Kind::Milestone => IssueEdit { milestone: Some(Some(candidate.value)), ..IssueEdit::default() },
            };
            store.update(cx, |store, cx| store.run_op(number, Op::Edit(edit), None, cx));
        });
        picker::open_dialog(kind, ctx.worktree.clone(), ctx.repo.clone(), exclude, on_pick, window, cx);
    }

    fn open_text_edit(&mut self, number: u64, title: &str, body: &str, window: &mut Window, cx: &mut Context<Self>) {
        let lang = crate::settings::language(cx);
        let title_state = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder(tr(lang, Tr::PrTitleLabel));
            state.set_value(title.to_owned(), window, cx);
            state
        });
        let body_state = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx).auto_grow(6, 16).placeholder(tr(lang, Tr::PrDescriptionLabel));
            state.set_value(body.to_owned(), window, cx);
            state
        });
        let subscriptions = vec![
            cx.subscribe_in(&title_state, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.save_text_edit(window, cx),
                _ => {}
            }),
            cx.subscribe(&body_state, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        title_state.focus_handle(cx).focus(window, cx);
        self.text_edit = Some(TextEdit { number, title: title_state, body: body_state, _subscriptions: subscriptions });
        cx.notify();
    }

    fn save_text_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.text_edit else { return };
        let title = edit.title.read(cx).value().trim().to_owned();
        if title.is_empty() {
            return;
        }
        let (number, body) = (edit.number, edit.body.read(cx).value().to_string());
        self.run_change(number, Op::EditText { title, body }, window, cx, |this, _, cx| {
            this.text_edit = None;
            cx.notify();
        });
    }

    pub(super) fn details_view(
        &self,
        ctx: &IssuesCtx,
        number: u64,
        state: &RepoState,
        lang: Language,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let slot = state.details.get(&number);
        let data = slot.and_then(|slot| slot.data.as_ref());
        let top = h_flex()
            .flex_shrink_0()
            .h(px(30.))
            .px_1()
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(theme.border)
            .child(
                Button::new("issue-back")
                    .ghost()
                    .small()
                    .icon(Icon::new(Ic::ArrowLeft))
                    .tooltip(tr(lang, Tr::IssuesBack))
                    .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
            )
            .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(theme.muted_foreground).child(format!("#{number}")))
            .child(
                tool_button("issue-refresh", Ic::RefreshCw, tr(lang, Tr::Refresh))
                    .loading(slot.is_some_and(|slot| slot.loading))
                    .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |store, cx| store.refresh(cx)))),
            );
        let body: AnyElement = match (data, slot.and_then(|slot| slot.error.as_ref())) {
            (Some(details), _) => self.details_body(ctx, number, details, state, lang, cx),
            (None, Some(LoadError::GhMissing)) => self.gh_problem(true, lang, cx),
            (None, Some(LoadError::NotAuthenticated)) => self.gh_problem(false, lang, cx),
            (None, Some(LoadError::Failed(message))) => self.failure(message, lang, cx),
            (None, None) => muted_line(tr(lang, Tr::DetLoading), cx),
        };
        v_flex()
            .size_full()
            .min_h_0()
            .child(top)
            .child(div().id("issue-scroll").flex_1().min_h_0().w_full().overflow_y_scroll().child(body))
            .into_any_element()
    }

    fn details_body(
        &self,
        ctx: &IssuesCtx,
        number: u64,
        details: &IssueDetails,
        state: &RepoState,
        lang: Language,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let summary = &details.summary;
        let editing = self.text_edit.as_ref().filter(|edit| edit.number == number);

        let title = match editing {
            Some(edit) => v_flex()
                .gap_1()
                .child(Input::new(&edit.title))
                .child(Textarea::new(&edit.body).small())
                .child(
                    h_flex()
                        .gap_1()
                        .justify_end()
                        .child(
                            Button::new("issue-edit-cancel")
                                .ghost()
                                .xsmall()
                                .label(tr(lang, Tr::Cancel))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.text_edit = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("issue-edit-save")
                                .primary()
                                .xsmall()
                                .loading(state.busy)
                                .label(tr(lang, Tr::DetSave))
                                .on_click(cx.listener(|this, _, window, cx| this.save_text_edit(window, cx))),
                        ),
                )
                .into_any_element(),
            None => h_flex()
                .gap_1()
                .items_start()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(15.))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(summary.title.clone()),
                )
                .child(div().flex_shrink_0().text_size(px(15.)).text_color(theme.muted_foreground).child(format!("#{number}")))
                .into_any_element(),
        };

        let now = now_unix_ms();
        let (state_icon, state_color) = state_look(format::state_kind(summary.state, summary.state_reason), theme);
        let white = Hsla::from(rgb(0xffffff));
        let badge = h_flex()
            .flex_shrink_0()
            .gap_1()
            .items_center()
            .px_2()
            .py_0p5()
            .rounded_full()
            .bg(state_color)
            .text_color(white)
            .text_size(px(11.))
            .child(Icon::new(state_icon).size(px(12.)).text_color(white))
            .child(tr(lang, format::state_text(summary.state, summary.state_reason)));
        let meta_text = tr(lang, Tr::IssuesHeaderMeta)
            .replace("{user}", &summary.author)
            .replace("{when}", &format::ago_text(lang, now, &summary.created_at))
            .replace("{comments}", &format::comments_count(lang, u64::from(summary.comment_count)));
        let meta = h_flex()
            .gap_2()
            .items_center()
            .child(badge)
            .child(div().flex_1().min_w_0().truncate().text_size(px(11.)).text_color(theme.muted_foreground).child(meta_text));

        let url = summary.url.clone();
        let copy_url = summary.url.clone();
        let panel = cx.weak_entity();
        let send = Button::new("issue-send")
            .ghost()
            .xsmall()
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(Icon::new(Ic::Send).size(px(12.)))
                    .child(div().text_size(px(11.)).child(tr(lang, Tr::PrSendToAgent)))
                    .child(Icon::new(Ic::ChevronDown).size(px(11.))),
            )
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu;
                for (mode, label) in [(AgentMode::Paste, Tr::IssuesSendPaste), (AgentMode::Worktree, Tr::IssuesSendWorktree)] {
                    let panel = panel.clone();
                    menu = menu.item(PopupMenuItem::new(tr(lang, label)).on_click(move |_, _, cx| {
                        let _ = panel.update(cx, |this, cx| this.send_to_agent(number, mode, cx));
                    }));
                }
                menu
            });
        let (edit_title, edit_body) = (summary.title.clone(), details.body.clone());
        let actions = h_flex()
            .gap_0p5()
            .flex_wrap()
            .items_center()
            .child(tool_button("issue-open", Ic::ExternalLink, tr(lang, Tr::PrOpenInBrowser)).on_click(move |_, _, cx| cx.open_url(&url)))
            .child(
                tool_button("issue-copy", Ic::Copy, tr(lang, Tr::PrCopyLink))
                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()))),
            )
            .child(send)
            .when(details.viewer_can_update && editing.is_none(), |row| {
                row.child(tool_button("issue-edit", Ic::Pencil, tr(lang, Tr::DetEdit)).on_click(cx.listener(
                    move |this, _, window, cx| this.open_text_edit(number, &edit_title, &edit_body, window, cx),
                )))
            });

        let notice = state.action_error.as_ref().map(|message| {
            h_flex()
                .items_start()
                .gap_1()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .line_clamp(4)
                        .text_size(px(11.))
                        .text_color(theme.red)
                        .child(message.lines().take(4).collect::<Vec<_>>().join("\n")),
                )
                .child(
                    tool_button("issue-dismiss", Ic::Close, tr(lang, Tr::GitDismiss))
                        .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |store, cx| store.dismiss_error(cx)))),
                )
        });
        let locked = details
            .locked
            .then(|| div().text_size(px(11.)).text_color(theme.warning).child(tr(lang, Tr::IssuesLocked)));

        v_flex()
            .gap_2()
            .p_2()
            .min_w_0()
            .child(title)
            .child(meta)
            .child(actions)
            .children(notice)
            .children(locked)
            .child(self.metadata(ctx, number, details, lang, cx))
            .child(self.description(ctx, number, details, editing.is_some(), lang, cx))
            .child(self.reactions_row(&details.id, &details.reactions, lang, cx))
            .child(self.comments_section(ctx, number, details, lang, cx))
            .child(self.composer_section(number, details, state.busy, lang, cx))
            .into_any_element()
    }

    fn description(
        &self,
        ctx: &IssuesCtx,
        number: u64,
        details: &IssueDetails,
        editing: bool,
        lang: Language,
        cx: &Context<Self>,
    ) -> AnyElement {
        if editing {
            return div().into_any_element();
        }
        let theme = cx.theme();
        if details.body.trim().is_empty() {
            return div()
                .text_size(px(11.))
                .text_color(theme.muted_foreground)
                .child(tr(lang, Tr::DetNoDescription))
                .into_any_element();
        }
        let link_ctx = GhLinkCtx::from_remote(&ctx.repo);
        let view = gh_markdown::view(("issue-body", number as usize), &details.body, &link_ctx, details.body_html.as_deref());
        div()
            .min_w_0()
            .p_2()
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border)
            .text_size(px(12.))
            .child(view)
            .into_any_element()
    }

    fn metadata(&self, ctx: &IssuesCtx, number: u64, details: &IssueDetails, lang: Language, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let collapsed = self.meta_collapsed;
        let can_edit = details.viewer_can_update;
        let summary = &details.summary;
        let header = h_flex()
            .id("issue-meta-head")
            .h(px(24.))
            .gap_1()
            .items_center()
            .cursor_pointer()
            .text_size(px(11.))
            .text_color(theme.muted_foreground)
            .child(Icon::new(if collapsed { Ic::ChevronRight } else { Ic::ChevronDown }).size(px(12.)))
            .child(tr(lang, Tr::IssuesDetailsSection))
            .on_click(cx.listener(|this, _, _, cx| {
                this.meta_collapsed = !this.meta_collapsed;
                cx.notify();
            }));
        if collapsed {
            return v_flex().child(header).into_any_element();
        }

        let none = || div().text_size(px(11.)).text_color(theme.muted_foreground).child(tr(lang, Tr::DetNone));
        let group = |title: Tr, kind: Kind, id: &'static str, exclude: Vec<String>, content: AnyElement, cx: &Context<Self>| {
            let (worktree, repo) = (ctx.worktree.clone(), ctx.repo.clone());
            let ctx = IssuesCtx { worktree, repo };
            v_flex()
                .gap_1()
                .child(
                    h_flex()
                        .items_center()
                        .child(div().flex_1().min_w_0().truncate().text_size(px(11.)).text_color(theme.muted_foreground).child(tr(lang, title)))
                        .when(can_edit, |row| {
                            row.child(tool_button(id, Ic::Plus, tr(lang, Tr::DetAdd)).on_click(cx.listener(
                                move |this, _, window, cx| this.open_picker(&ctx, number, kind, exclude.clone(), window, cx),
                            )))
                        }),
                )
                .child(content)
        };

        let assignees = if summary.assignees.is_empty() {
            none().into_any_element()
        } else {
            h_flex()
                .flex_wrap()
                .gap_1()
                .children(summary.assignees.iter().enumerate().map(|(index, login)| {
                    let login = login.clone();
                    let remove = can_edit.then(|| {
                        let login = login.clone();
                        (("issue-assignee-x", index), cx.listener(move |this, _: &gpui_kit::ClickEvent, _, cx| {
                            this.apply_edit(number, IssueEdit { remove_assignees: vec![login.clone()], ..IssueEdit::default() }, cx)
                        }))
                    });
                    self.chip(("issue-assignee", index), div().child(login.clone()).into_any_element(), remove, lang, cx)
                }))
                .into_any_element()
        };
        let labels = if summary.labels.is_empty() {
            none().into_any_element()
        } else {
            h_flex()
                .flex_wrap()
                .gap_1()
                .children(summary.labels.iter().enumerate().map(|(index, label)| {
                    let name = label.name.clone();
                    let remove = can_edit.then(|| {
                        (("issue-label-x", index), cx.listener(move |this, _: &gpui_kit::ClickEvent, _, cx| {
                            this.apply_edit(number, IssueEdit { remove_labels: vec![name.clone()], ..IssueEdit::default() }, cx)
                        }))
                    });
                    self.chip(("issue-label", index), label_pill(label).into_any_element(), remove, lang, cx)
                }))
                .into_any_element()
        };
        let milestone = match &details.milestone {
            None => none().into_any_element(),
            Some(title) => {
                let remove = can_edit.then(|| {
                    (("issue-milestone-x", 0usize), cx.listener(move |this, _: &gpui_kit::ClickEvent, _, cx| {
                        this.apply_edit(number, IssueEdit { milestone: Some(None), ..IssueEdit::default() }, cx)
                    }))
                });
                h_flex()
                    .child(self.chip(("issue-milestone", 0usize), div().child(title.clone()).into_any_element(), remove, lang, cx))
                    .into_any_element()
            }
        };
        let linked = (!details.linked_prs.is_empty()).then(|| {
            v_flex()
                .gap_1()
                .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child(tr(lang, Tr::IssuesLinkedPrs)))
                .children(details.linked_prs.iter().enumerate().map(|(index, pr)| self.linked_pr(pr, index, ctx, cx)))
        });

        let label_names: Vec<String> = summary.labels.iter().map(|label| label.name.clone()).collect();
        v_flex()
            .gap_2()
            .p_2()
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border)
            .child(header)
            .child(group(Tr::IssuesAssignees, Kind::Assignee, "issue-add-assignee", summary.assignees.clone(), assignees, cx))
            .child(group(Tr::IssuesLabels, Kind::Label, "issue-add-label", label_names, labels, cx))
            .child(group(
                Tr::IssuesMilestone,
                Kind::Milestone,
                "issue-set-milestone",
                details.milestone.clone().into_iter().collect(),
                milestone,
                cx,
            ))
            .children(linked)
            .into_any_element()
    }

    /// A small tinted pill with an optional remove "x".
    fn chip(
        &self,
        id: (&'static str, usize),
        content: AnyElement,
        remove: Option<((&'static str, usize), impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static)>,
        lang: Language,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let remove_tip = tr(lang, Tr::DetRemove);
        h_flex()
            .id(id)
            .max_w_full()
            .min_w_0()
            .px_1()
            .gap_1()
            .items_center()
            .rounded_sm()
            .bg(theme.muted_foreground.opacity(0.15))
            .text_size(px(11.))
            .child(div().min_w_0().truncate().child(content))
            .children(remove.map(|(id, handler)| {
                div()
                    .id(id)
                    .flex_shrink_0()
                    .cursor_pointer()
                    .text_color(theme.muted_foreground)
                    .hover(|style| style.text_color(theme.red))
                    .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(remove_tip).build(window, cx))
                    .on_click(handler)
                    .child(Icon::new(Ic::Close).size(px(10.)))
            }))
            .into_any_element()
    }

    fn linked_pr(&self, pr: &LinkedPr, index: usize, ctx: &IssuesCtx, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (icon, color) = match pr.state.as_str() {
            "MERGED" => (Ic::GitMerge, Hsla::from(rgb(PURPLE))),
            "CLOSED" => (Ic::GitPullRequestClosed, theme.red),
            _ => (Ic::GitPullRequest, theme.green),
        };
        let same_repo = pr.repo.eq_ignore_ascii_case(&format!("{}/{}", ctx.repo.owner, ctx.repo.name));
        let label = if same_repo { format!("#{} {}", pr.number, pr.title) } else { format!("{}#{} {}", pr.repo, pr.number, pr.title) };
        let url = pr.url.clone();
        h_flex()
            .id(("issue-linked-pr", index))
            .gap_1()
            .items_center()
            .cursor_pointer()
            .hover(|style| style.bg(theme.list_hover))
            .text_size(px(11.5))
            .on_click(move |_, _, cx| cx.open_url(&url))
            .child(Icon::new(icon).size(px(13.)).text_color(color).flex_shrink_0())
            .child(div().flex_1().min_w_0().truncate().child(SharedString::from(label)))
            .into_any_element()
    }
}
