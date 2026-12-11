//! The composer at the bottom of an issue: comment, close (with or without a comment) and reopen.

use gpui_kit::assets::IconName as Ic;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Textarea;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{AnyElement, Context, IntoElement as _, ParentElement as _, Styled as _, Window, div, px};
use sich_git::forge::{CloseReason, IssueDetails, IssueState};

use std::rc::Rc;

use super::IssuesPanel;
use crate::i18n::{Language, Tr, tr};
use crate::issues_store::Op;
use crate::worktree_dialogs;

impl IssuesPanel {
    /// Sends `op` and runs `on_ok` (with the window) when GitHub accepted it. Nothing happens
    /// while another change runs.
    pub(super) fn run_change(
        &mut self,
        number: u64,
        op: Op,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_ok: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let (sender, receiver) = futures::channel::oneshot::channel::<Result<(), String>>();
        let done: crate::issues_store::Done<()> = Box::new(move |result, _| {
            let _ = sender.send(result);
        });
        let accepted = self.store.update(cx, |store, cx| store.run_op(number, op, Some(done), cx));
        if !accepted {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(())) = receiver.await {
                let _ = this.update_in(cx, |this, window, cx| on_ok(this, window, cx));
            }
        })
        .detach();
    }

    fn composer_text(&self, cx: &gpui_kit::App) -> String {
        self.composer().map(|input| input.read(cx).value().trim().to_owned()).unwrap_or_default()
    }

    pub(super) fn submit_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(number) = self.current_number(cx) else { return };
        let text = self.composer_text(cx);
        if text.is_empty() {
            return;
        }
        self.run_change(number, Op::Comment(text), window, cx, |this, _, cx| {
            this.clear_composer = true;
            cx.notify();
        });
    }

    fn close_issue(&mut self, reason: CloseReason, window: &mut Window, cx: &mut Context<Self>) {
        let Some(number) = self.current_number(cx) else { return };
        let text = self.composer_text(cx);
        let comment = (!text.is_empty()).then_some(text);
        self.run_change(number, Op::Close { reason, comment }, window, cx, |this, _, cx| {
            this.clear_composer = true;
            cx.notify();
        });
    }

    fn reopen_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(number) = self.current_number(cx) else { return };
        self.run_change(number, Op::Reopen, window, cx, |_, _, _| {});
    }

    /// Asks before deleting issue `number` for good; an error shows in the view's error notice.
    fn confirm_delete_issue(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        let lang = crate::settings::language(cx);
        let store = self.store.clone();
        worktree_dialogs::open_confirm(
            window,
            cx,
            tr(lang, Tr::IssuesDelete).into(),
            tr(lang, Tr::IssuesDeleteConfirm).replace("{n}", &number.to_string()),
            None,
            tr(lang, Tr::IssuesDelete),
            true,
            Rc::new(move |_, cx| {
                let done: crate::issues_store::Done<()> = Box::new(|_, _| {});
                store.update(cx, |store, cx| store.delete_issue(number, done, cx));
            }),
        );
    }

    pub(super) fn composer_section(
        &self,
        number: u64,
        details: &IssueDetails,
        busy: bool,
        lang: Language,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(input) = self.composer() else { return div().into_any_element() };
        let has_text = !self.composer_text(cx).is_empty();
        let open = details.summary.state == IssueState::Open;

        let state_button = details.viewer_can_update.then(|| {
            if open {
                let panel = cx.weak_entity();
                let label = tr(lang, if has_text { Tr::IssuesCloseWithComment } else { Tr::IssuesClose });
                Button::new("issue-close")
                    .ghost()
                    .xsmall()
                    .disabled(busy)
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(Icon::new(Ic::CircleCheck).size(px(12.)))
                            .child(div().text_size(px(11.)).child(label))
                            .child(Icon::new(Ic::ChevronDown).size(px(11.))),
                    )
                    .dropdown_menu(move |menu, _, _| {
                        let mut menu = menu;
                        for (reason, text) in
                            [(CloseReason::Completed, Tr::IssuesCloseCompleted), (CloseReason::NotPlanned, Tr::IssuesCloseNotPlanned)]
                        {
                            let panel = panel.clone();
                            menu = menu.item(PopupMenuItem::new(tr(lang, text)).on_click(move |_, window, cx| {
                                let _ = panel.update(cx, |this, cx| this.close_issue(reason, window, cx));
                            }));
                        }
                        menu
                    })
                    .into_any_element()
            } else {
                Button::new("issue-reopen")
                    .ghost()
                    .xsmall()
                    .disabled(busy)
                    .icon(Icon::new(Ic::CircleDot))
                    .label(tr(lang, Tr::IssuesReopen))
                    .on_click(cx.listener(|this, _, window, cx| this.reopen_issue(window, cx)))
                    .into_any_element()
            }
        });

        v_flex()
            .gap_1()
            .child(Textarea::new(input).small().disabled(busy))
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(div().flex_1().children(state_button))
                    .children(details.viewer_can_update.then(|| {
                        Button::new("issue-delete")
                            .danger()
                            .ghost()
                            .xsmall()
                            .disabled(busy)
                            .icon(Icon::new(Ic::Trash))
                            .label(tr(lang, Tr::IssuesDelete))
                            .on_click(cx.listener(move |this, _, window, cx| this.confirm_delete_issue(number, window, cx)))
                    }))
                    .child(
                        Button::new("issue-comment-send")
                            .primary()
                            .xsmall()
                            .loading(busy)
                            .disabled(busy || !has_text)
                            .label(tr(lang, Tr::IssuesComment))
                            .on_click(cx.listener(|this, _, window, cx| this.submit_comment(window, cx))),
                    ),
            )
            .into_any_element()
    }
}
