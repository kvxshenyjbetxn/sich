//! The "New issue" dialog: title, description, labels, assignees and a milestone. Errors stay
//! inline so the typed text is never lost; on success the new issue opens in the tab.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::assets::IconName as Ic;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px, rgb,
};
use sich_git::forge::NewIssue;

use super::IssuesPanel;
use super::picker::{self, Candidate, Kind, PickerView};
use crate::i18n::{Tr, tr};
use crate::issues_store::{IssuesCtx, IssuesStore};
use crate::settings;

/// The values chosen so far; pure so the toggling rules can be tested.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Choices {
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    pub milestone: Option<String>,
}

impl Choices {
    pub(super) fn add(&mut self, kind: Kind, value: String) {
        let list = match kind {
            Kind::Label => &mut self.labels,
            Kind::Assignee => &mut self.assignees,
            Kind::Milestone => {
                self.milestone = Some(value);
                return;
            }
        };
        if !list.iter().any(|v| v.eq_ignore_ascii_case(&value)) {
            list.push(value);
        }
    }

    pub(super) fn remove(&mut self, kind: Kind, value: &str) {
        match kind {
            Kind::Label => self.labels.retain(|v| v != value),
            Kind::Assignee => self.assignees.retain(|v| v != value),
            Kind::Milestone => self.milestone = None,
        }
    }

    pub(super) fn current(&self, kind: Kind) -> Vec<String> {
        match kind {
            Kind::Label => self.labels.clone(),
            Kind::Assignee => self.assignees.clone(),
            Kind::Milestone => self.milestone.clone().into_iter().collect(),
        }
    }
}

/// The request for `title`/`body`/`choices`, or `None` while the title is blank.
pub(super) fn build_new_issue(title: &str, body: &str, choices: &Choices) -> Option<NewIssue> {
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    Some(NewIssue {
        title: title.to_owned(),
        body: body.to_owned(),
        labels: choices.labels.clone(),
        assignees: choices.assignees.clone(),
        milestone: choices.milestone.clone(),
    })
}

impl IssuesPanel {
    pub(super) fn open_new_issue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ctx) = self.store.read(cx).ctx().cloned() else { return };
        if window.has_active_dialog(cx) {
            return;
        }
        let store = self.store.clone();
        let view = cx.new(|cx| NewIssueDialog::new(store, ctx, window, cx));
        let focus_first = Cell::new(true);
        window.open_dialog(cx, move |dialog, window, cx| {
            let lang = settings::language(cx);
            if focus_first.replace(false) {
                view.read(cx).title.focus_handle(cx).focus(window, cx);
            }
            dialog.title(tr(lang, Tr::IssuesNew)).w(px(480.)).child(view.clone())
        });
    }
}

struct NewIssueDialog {
    store: Entity<IssuesStore>,
    ctx: IssuesCtx,
    title: Entity<InputState>,
    body: Entity<TextareaState>,
    choices: Choices,
    /// The picker shown inline, with the kind it picks.
    picking: Option<(Kind, Entity<PickerView>)>,
    submitting: bool,
    error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl NewIssueDialog {
    fn new(store: Entity<IssuesStore>, ctx: IssuesCtx, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let lang = settings::language(cx);
        let title = cx.new(|cx| InputState::new(window, cx).placeholder(tr(lang, Tr::PrTitleLabel)));
        let body = cx.new(|cx| TextareaState::new(window, cx).rows(8).placeholder(tr(lang, Tr::PrDescriptionLabel)));
        let subscriptions = vec![
            cx.subscribe_in(&title, window, |this, _, event, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.submit(window, cx),
                _ => {}
            }),
            cx.subscribe(&body, |_, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
        ];
        Self {
            store,
            ctx,
            title,
            body,
            choices: Choices::default(),
            picking: None,
            submitting: false,
            error: None,
            _subscriptions: subscriptions,
        }
    }

    fn start_pick(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let on_pick: picker::OnPick = Rc::new(move |candidate: Candidate, _, cx: &mut App| {
            let _ = this.update(cx, |this, cx| {
                this.choices.add(kind, candidate.value);
                this.picking = None;
                cx.notify();
            });
        });
        let (worktree, repo) = (self.ctx.worktree.clone(), self.ctx.repo.clone());
        let exclude = self.choices.current(kind);
        let view = cx.new(|cx| PickerView::new(kind, worktree, repo, exclude, on_pick, window, cx));
        view.read(cx).filter_handle(cx).focus(window, cx);
        self.picking = Some((kind, view));
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.submitting {
            return;
        }
        let title = self.title.read(cx).value().to_string();
        let body = self.body.read(cx).value().to_string();
        let Some(new) = build_new_issue(&title, &body, &self.choices) else { return };
        self.submitting = true;
        self.error = None;
        let (sender, receiver) = futures::channel::oneshot::channel::<Result<u64, String>>();
        let done: crate::issues_store::Done<u64> = Box::new(move |result, _| {
            let _ = sender.send(result);
        });
        self.store.update(cx, |store, cx| store.create_issue(new, done, cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = receiver.await.unwrap_or_else(|_| Err(String::new()));
            let _ = this.update_in(cx, |this, window, cx| {
                this.submitting = false;
                match result {
                    Ok(_) => window.close_dialog(cx),
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn section(&self, kind: Kind, label: Tr, cx: &Context<Self>) -> impl IntoElement {
        let lang = settings::language(cx);
        let theme = cx.theme();
        let values = self.choices.current(kind);
        let chips = values.into_iter().enumerate().map(|(index, value)| {
            let shown = value.clone();
            h_flex()
                .id(("issue-new-chip", index + 1000 * kind as usize))
                .gap_1()
                .items_center()
                .px_1()
                .rounded_sm()
                .bg(theme.muted_foreground.opacity(0.15))
                .text_size(px(11.))
                .child(shown)
                .child(
                    div()
                        .id(("issue-new-chip-x", index + 1000 * kind as usize))
                        .cursor_pointer()
                        .text_color(theme.muted_foreground)
                        .child(Icon::new(Ic::Close).size(px(10.)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.choices.remove(kind, &value);
                            cx.notify();
                        })),
                )
        });
        h_flex()
            .gap_1()
            .items_center()
            .flex_wrap()
            .child(div().w(px(80.)).text_size(px(11.)).text_color(theme.muted_foreground).child(tr(lang, label)))
            .children(chips)
            .child(
                Button::new(("issue-new-add", kind as usize))
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(Ic::Plus))
                    .tooltip(tr(lang, Tr::DetAdd))
                    .on_click(cx.listener(move |this, _, window, cx| this.start_pick(kind, window, cx))),
            )
    }
}

impl Render for NewIssueDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = settings::language(cx);
        let theme = cx.theme().clone();
        let can_submit = !self.submitting && !self.title.read(cx).value().trim().is_empty();
        let _ = Hsla::from(rgb(0));
        let picker = self.picking.as_ref().map(|(_, view)| view.clone());
        v_flex()
            .gap_2()
            .child(Input::new(&self.title))
            .child(Textarea::new(&self.body))
            .child(self.section(Kind::Label, Tr::IssuesLabels, cx))
            .child(self.section(Kind::Assignee, Tr::IssuesAssignees, cx))
            .child(self.section(Kind::Milestone, Tr::IssuesMilestone, cx))
            .children(picker.map(|view| div().p_1().rounded(px(6.)).border_1().border_color(theme.border).child(view)))
            .children(self.error.as_ref().map(|error| {
                div().text_size(px(11.)).text_color(theme.red).line_clamp(4).child(error.clone())
            }))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(Button::new("issue-new-cancel").ghost().small().label(tr(lang, Tr::Cancel)).on_click(
                        |_, window, cx| window.close_dialog(cx),
                    ))
                    .child(
                        Button::new("issue-new-create")
                            .primary()
                            .small()
                            .loading(self.submitting)
                            .disabled(!can_submit)
                            .label(tr(lang, Tr::Create))
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_title_builds_nothing() {
        assert_eq!(build_new_issue("   ", "body", &Choices::default()), None);
    }

    #[test]
    fn request_carries_trimmed_title_and_choices() {
        let mut choices = Choices::default();
        choices.add(Kind::Label, "bug".into());
        choices.add(Kind::Assignee, "alice".into());
        choices.add(Kind::Milestone, "v1".into());
        let new = build_new_issue("  Crash  ", "details", &choices).unwrap();
        assert_eq!(new.title, "Crash");
        assert_eq!(new.body, "details");
        assert_eq!(new.labels, ["bug"]);
        assert_eq!(new.assignees, ["alice"]);
        assert_eq!(new.milestone.as_deref(), Some("v1"));
    }

    #[test]
    fn choices_dedupe_and_remove() {
        let mut choices = Choices::default();
        choices.add(Kind::Label, "bug".into());
        choices.add(Kind::Label, "BUG".into());
        assert_eq!(choices.labels, ["bug"]);
        choices.add(Kind::Milestone, "a".into());
        choices.add(Kind::Milestone, "b".into());
        assert_eq!(choices.milestone.as_deref(), Some("b"));
        choices.remove(Kind::Milestone, "b");
        choices.remove(Kind::Label, "bug");
        assert_eq!(choices, Choices::default());
    }
}
