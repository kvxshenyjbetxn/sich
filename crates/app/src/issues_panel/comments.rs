//! The discussion of an issue: comment cards, reactions and the editing of own comments.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use gpui_kit::assets::IconName as Ic;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::{ActiveTheme as _, Icon, Selectable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, AppContext as _, Context, ElementId, Entity, Focusable as _, InteractiveElement as _,
    IntoElement as _, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, div, px,
};
use sich_git::forge::{IssueComment, IssueDetails, Reaction, ReactionKind};

use super::format;
use super::{IssuesPanel, tool_button};
use crate::gh_markdown::{self, GhLinkCtx};
use crate::i18n::{Language, Tr, tr};
use crate::issues_store::{IssuesCtx, Op};
use crate::sidebar::now_unix_ms;
use crate::worktree_dialogs;

/// A comment being edited.
pub(crate) struct CommentEdit {
    pub id: String,
    pub state: Entity<TextareaState>,
    _subscription: Subscription,
}

fn eid(name: &'static str, key: &str) -> ElementId {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    (name, hasher.finish() as usize).into()
}

impl IssuesPanel {
    pub(super) fn comments_section(
        &self,
        ctx: &IssuesCtx,
        number: u64,
        details: &IssueDetails,
        lang: Language,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let heading = div()
            .text_size(px(11.))
            .text_color(theme.muted_foreground)
            .child(tr(lang, Tr::IssuesCommentsCount).replace("{n}", &details.comments.len().to_string()));
        let now = now_unix_ms();
        let url = details.summary.url.clone();
        let truncated = details.comments_truncated.then(|| {
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme.warning)
                        .child(tr(lang, Tr::IssuesTruncated).replace("{n}", &details.comments.len().to_string())),
                )
                .child(
                    h_flex().child(
                        Button::new("issue-open-all")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Ic::ExternalLink))
                            .label(tr(lang, Tr::PrOpenInBrowser))
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    ),
                )
        });
        v_flex()
            .gap_2()
            .child(heading)
            .children(details.comments.iter().map(|comment| self.comment_card(ctx, number, comment, lang, now, cx)))
            .children(truncated)
            .into_any_element()
    }

    fn comment_card(
        &self,
        ctx: &IssuesCtx,
        number: u64,
        comment: &IssueComment,
        lang: Language,
        now: u64,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let id = comment.id.clone();
        let when = format::ago_text(lang, now, &comment.created_at);
        let absolute = format::absolute_local(&comment.created_at).map(SharedString::from);
        let editing_here = self.editing.as_ref().is_some_and(|edit| edit.id == id);
        let role = comment.author_association.as_deref().and_then(format::association_text);
        let header = h_flex()
            .gap_1()
            .items_center()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(comment.author.clone()),
            )
            .children(role.map(|role| {
                div()
                    .flex_shrink_0()
                    .px_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(theme.border)
                    .text_size(px(10.))
                    .text_color(theme.muted_foreground)
                    .child(tr(lang, role))
            }))
            .child(
                div()
                    .id(eid("issue-comment-when", &id))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(theme.muted_foreground)
                    .when_some(absolute, |node, text| {
                        node.tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(text.clone()).build(window, cx)
                        })
                    })
                    .child(when),
            )
            .when(comment.viewer_can_update && !editing_here, |row| {
                let (edit_id, body) = (id.clone(), comment.body.clone());
                row.child(tool_button(eid("issue-comment-edit", &id), Ic::Pencil, tr(lang, Tr::CommentsEdit)).on_click(
                    cx.listener(move |this, _, window, cx| this.start_comment_edit(&edit_id, &body, window, cx)),
                ))
            })
            .when(comment.viewer_can_delete && !editing_here, |row| {
                let delete_id = id.clone();
                row.child(tool_button(eid("issue-comment-delete", &id), Ic::Trash, tr(lang, Tr::CommentsDelete)).on_click(
                    cx.listener(move |this, _, window, cx| this.confirm_delete_comment(number, &delete_id, window, cx)),
                ))
            });

        let body: AnyElement = match self.editing.as_ref().filter(|edit| edit.id == id) {
            Some(edit) => self.comment_editor(edit, number, lang, cx),
            None => {
                let link_ctx = GhLinkCtx::from_remote(&ctx.repo);
                let view = gh_markdown::view(eid("issue-comment-md", &id), &comment.body, &link_ctx, comment.body_html.as_deref());
                div().min_w_0().text_size(px(12.)).child(view).into_any_element()
            }
        };
        v_flex()
            .id(eid("issue-comment", &id))
            .gap_1()
            .min_w_0()
            .p(px(6.))
            .rounded(px(6.))
            .border_1()
            .border_color(theme.border)
            .child(header)
            .child(body)
            .child(self.reactions_row(&comment.id, &comment.reactions, lang, cx))
            .into_any_element()
    }

    fn comment_editor(&self, edit: &CommentEdit, _number: u64, lang: Language, cx: &Context<Self>) -> AnyElement {
        let busy = self.store.read(cx).state().is_some_and(|state| state.busy);
        v_flex()
            .gap_1()
            .child(Textarea::new(&edit.state).small())
            .child(
                h_flex()
                    .gap_1()
                    .justify_end()
                    .child(
                        Button::new("issue-comment-cancel")
                            .ghost()
                            .xsmall()
                            .label(tr(lang, Tr::Cancel))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.editing = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("issue-comment-save")
                            .primary()
                            .xsmall()
                            .loading(busy)
                            .label(tr(lang, Tr::CommentsSave))
                            .on_click(cx.listener(|this, _, window, cx| this.save_comment_edit(window, cx))),
                    ),
            )
            .into_any_element()
    }

    /// The reaction chips of the issue or of a comment (`subject` is its node id) and the picker.
    pub(super) fn reactions_row(&self, subject: &str, reactions: &[Reaction], lang: Language, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let picker_open = self.reaction_picker.as_deref() == Some(subject);
        let chips = reactions.iter().map(|reaction| {
            let (kind, node, active) = (reaction.content, subject.to_owned(), reaction.viewer_has);
            div()
                .id(eid("issue-react", &format!("{subject}{}", kind.graphql())))
                .px_1()
                .rounded_sm()
                .cursor_pointer()
                .border_1()
                .border_color(if active { theme.primary } else { theme.border })
                .bg(if active { theme.primary.opacity(0.15) } else { theme.border.opacity(0.0) })
                .text_size(px(11.))
                .child(format!("{} {}", kind.emoji(), reaction.count))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_reaction(&node, kind, !active, cx)))
        });
        let toggle = subject.to_owned();
        let add = Button::new(eid("issue-react-add", subject))
            .ghost()
            .xsmall()
            .icon(Icon::new(Ic::Plus))
            .selected(picker_open)
            .tooltip(tr(lang, Tr::CommentsAddReaction))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.reaction_picker = if this.reaction_picker.as_deref() == Some(toggle.as_str()) { None } else { Some(toggle.clone()) };
                cx.notify();
            }));
        let picker = picker_open.then(|| {
            h_flex().gap_1().flex_wrap().children(ReactionKind::ALL.into_iter().map(|kind| {
                let node = subject.to_owned();
                let has = reactions.iter().any(|reaction| reaction.content == kind && reaction.viewer_has);
                Button::new(eid("issue-pick", &format!("{subject}{}", kind.graphql())))
                    .ghost()
                    .xsmall()
                    .label(kind.emoji())
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_reaction(&node, kind, !has, cx)))
            }))
        });
        v_flex()
            .gap_1()
            .child(h_flex().gap_1().flex_wrap().items_center().children(chips).child(add))
            .children(picker)
            .into_any_element()
    }

    pub(super) fn toggle_reaction(&mut self, subject: &str, kind: ReactionKind, add: bool, cx: &mut Context<Self>) {
        self.reaction_picker = None;
        let Some(number) = self.current_number(cx) else { return };
        let op = Op::React { subject: subject.to_owned(), kind, add };
        self.store.update(cx, |store, cx| store.run_op(number, op, None, cx));
        cx.notify();
    }

    fn start_comment_edit(&mut self, id: &str, body: &str, window: &mut Window, cx: &mut Context<Self>) {
        let lang = crate::settings::language(cx);
        let state = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 10)
                .placeholder(tr(lang, Tr::IssuesComposerPlaceholder))
                .default_value(body.to_owned())
        });
        let subscription = cx.subscribe_in(&state, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { secondary: true, shift: false }) {
                this.save_comment_edit(window, cx);
            }
        });
        state.focus_handle(cx).focus(window, cx);
        self.editing = Some(CommentEdit { id: id.to_owned(), state, _subscription: subscription });
        cx.notify();
    }

    fn save_comment_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(number) = self.current_number(cx) else { return };
        let Some(edit) = &self.editing else { return };
        let body = edit.state.read(cx).value().trim().to_owned();
        if body.is_empty() {
            return;
        }
        let id = edit.id.clone();
        self.run_change(number, Op::UpdateComment { id, body }, window, cx, |this, _, cx| {
            this.editing = None;
            cx.notify();
        });
    }

    fn confirm_delete_comment(&mut self, number: u64, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let lang = crate::settings::language(cx);
        let (store, id) = (self.store.clone(), id.to_owned());
        worktree_dialogs::open_confirm(
            window,
            cx,
            tr(lang, Tr::CommentsDelete).into(),
            tr(lang, Tr::CommentsDeleteWarning).to_owned(),
            None,
            tr(lang, Tr::CommentsDelete),
            true,
            Rc::new(move |_, cx| {
                let op = Op::DeleteComment { id: id.clone() };
                store.update(cx, |store, cx| store.run_op(number, op, None, cx));
            }),
        );
    }
}
