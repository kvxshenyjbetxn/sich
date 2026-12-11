//! Chat view of a Claude Code terminal pane: toolbar, message body, live strip, permission card
//! and composer. The `claude` CLI keeps running in the PTY; the chat only reads its status and
//! types into it like the user would.

mod feed;
mod logic;
mod render_rows;
mod rows;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName as Ic;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Size, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, AppContext as _, ClickEvent, Context, Entity, Focusable as _, FollowMode, InteractiveElement as _,
    IntoElement, ListAlignment, ListState, Task, list,
    ParentElement as _, Render, Styled as _, Subscription, Transformation, WeakEntity, Window, div, percentage,
    px, rgb,
};
use sich_proto::{AgentKind, AgentStatus, TermId};

use crate::agent_badge::{BadgeKind, agent_icon_element, badge_color, badge_for, sidebar_model};
use crate::app_view::AppView;
use crate::daemon_client::DaemonPool;
use crate::chat::{Question, ToolDetail};
use crate::i18n::{Language, Tr, tr};
use crate::settings;
use crate::spin::Spin;
use crate::view::TerminalView;

use feed::{Feed, FeedInput, Snapshot, Update};
use render_rows::{RowEnv, render_row};

pub use logic::{
    ComposerAction, PaneMode, PermissionChoice, chat_available, composer_action, effective_mode, interrupt_bytes,
    permission_keys, should_send,
};
use logic::{QuestionMode, option_key, question_mode};

/// Width of the centered content column (messages and composer).
const COLUMN_W: f32 = 760.;
const TOOLBAR_H: f32 = 30.;
const SPIN_PERIOD: Duration = Duration::from_millis(1000);
/// How often the transcript file is polled while the chat is shown.
const POLL_INTERVAL: Duration = Duration::from_millis(400);

pub struct ChatPane {
    term: TermId,
    app: WeakEntity<AppView>,
    view: Entity<TerminalView>,
    client: DaemonPool,
    agent: Option<AgentStatus>,
    input: Entity<TextareaState>,
    _input_sub: Subscription,
    list: ListState,
    /// Latest conversation from the background poller.
    snapshot: Option<Arc<Snapshot>>,
    /// Open thinking blocks, tool cards and command outputs (by item key).
    expanded: HashSet<String>,
    /// Tool results shown in full (by tool key).
    show_all: HashSet<String>,
    /// The list follows the tail (the user has not scrolled up).
    following: bool,
    /// Dropped (and so cancelled) when the pane leaves chat mode.
    poller: Option<Task<()>>,
}

impl ChatPane {
    pub fn new(
        term: TermId,
        app: WeakEntity<AppView>,
        view: Entity<TerminalView>,
        client: DaemonPool,
        agent: Option<AgentStatus>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let lang = settings::language(cx);
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder(tr(lang, Tr::ChatPlaceholder))
        });
        let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { shift, .. } => {
                if composer_action(true, *shift) == Some(ComposerAction::Send) {
                    this.send(window, cx);
                }
            }
            _ => {}
        });
        let list = ListState::new(0, ListAlignment::Top, px(400.));
        list.set_follow_mode(FollowMode::Tail);
        let weak = cx.weak_entity();
        list.set_scroll_handler(move |event, _, cx| {
            let following = event.is_following_tail;
            let _ = weak.update(cx, |pane, cx| {
                if pane.following != following {
                    pane.following = following;
                    cx.notify();
                }
            });
        });
        let mut pane = Self {
            term,
            app,
            view,
            client,
            agent,
            input,
            _input_sub: sub,
            list,
            snapshot: None,
            expanded: HashSet::new(),
            show_all: HashSet::new(),
            following: true,
            poller: None,
        };
        pane.set_active(true, cx);
        pane
    }

    /// Called by the app on every status change of the terminal.
    pub fn set_agent(&mut self, agent: Option<AgentStatus>, cx: &mut Context<Self>) {
        if self.agent != agent {
            self.agent = agent;
            cx.notify();
        }
    }

    /// The transcript is polled only while the pane shows the chat.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if !active {
            self.poller = None;
        } else if self.poller.is_none() {
            self.start_poller(cx);
        }
    }

    fn feed_input(&self, claude_dir: &Option<std::path::PathBuf>, cx: &gpui_kit::App) -> FeedInput {
        let hint = self
            .app
            .upgrade()
            .and_then(|app| app.read(cx).ctx_ui.view(self.term).and_then(|view| view.transcript_path.clone()));
        FeedInput {
            session: self.agent.as_ref().and_then(|a| a.session_id.clone()),
            hint,
            claude_dir: claude_dir.clone(),
        }
    }

    /// Polls the transcript on the background executor; the UI thread only applies the result.
    fn start_poller(&mut self, cx: &mut Context<Self>) {
        let prev = self.snapshot.clone();
        self.poller = Some(cx.spawn(async move |this, cx| {
            let claude_dir = crate::chat::claude_dir();
            let mut feed = Feed::resume(prev);
            loop {
                let Ok(input) = this.update(cx, |pane, cx| pane.feed_input(&claude_dir, cx)) else { break };
                let (next, update) = cx
                    .background_executor()
                    .spawn(async move {
                        let update = feed.step(&input);
                        (feed, update)
                    })
                    .await;
                feed = next;
                if let Some(update) = update
                    && this.update(cx, |pane, cx| pane.apply(update, cx)).is_err()
                {
                    break;
                }
                cx.background_executor().timer(POLL_INTERVAL).await;
            }
        }));
    }

    /// Takes a new snapshot and updates the list rows it changed.
    fn apply(&mut self, update: Update, cx: &mut Context<Self>) {
        let total = update.snapshot.as_ref().map_or(0, |s| s.transcript.items.len());
        if let Some(splice) = update.splice {
            let end = splice.start + splice.old_len;
            if end <= self.list.item_count() {
                self.list.splice(splice.start..end, splice.new_len);
            }
        }
        self.snapshot = update.snapshot;
        if self.list.item_count() != total {
            self.list.reset(total);
            self.list.set_follow_mode(FollowMode::Tail);
        }
        cx.notify();
    }

    fn toggle_expanded(&mut self, key: &str, ix: usize, cx: &mut Context<Self>) {
        if !self.expanded.remove(key) {
            self.expanded.insert(key.to_string());
        }
        self.list.remeasure_items(ix..ix + 1);
        cx.notify();
    }

    fn toggle_show_all(&mut self, key: &str, ix: usize, cx: &mut Context<Self>) {
        if !self.show_all.remove(key) {
            self.show_all.insert(key.to_string());
        }
        self.list.remeasure_items(ix..ix + 1);
        cx.notify();
    }

    fn jump_to_end(&mut self, cx: &mut Context<Self>) {
        self.list.set_follow_mode(FollowMode::Tail);
        self.following = true;
        cx.notify();
    }

    pub fn focus_composer(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.read(cx).focus_handle(cx).focus(window, cx);
    }

    /// Deferred: `set_pane_mode` updates this pane again, which would be a double lease (panic)
    /// while our own click handler still holds it.
    fn switch_to_terminal(&self, window: &mut Window, cx: &mut Context<Self>) {
        let (term, app) = (self.term, self.app.clone());
        window.defer(cx, move |window, cx| {
            let _ = app.update(cx, |app, cx| app.set_pane_mode(term, PaneMode::Terminal, window, cx));
        });
    }

    /// Types the composer text into the terminal like a paste followed by Enter.
    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        if !should_send(&text) {
            return;
        }
        let pasted = self.view.update(cx, |view, cx| view.paste_text(text.trim_end(), cx));
        if !pasted {
            return;
        }
        self.input.update(cx, |input, cx| input.set_value("", window, cx));
        let (client, term) = (self.client.clone(), self.term);
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(crate::view::SUBMIT_DELAY).await;
            client.send_input(term, b"\r".to_vec());
        })
        .detach();
        cx.notify();
    }

    fn answer(&self, choice: PermissionChoice) {
        self.client.send_input(self.term, permission_keys(choice).to_vec());
    }

    /// Sends the digit key of option `n` (1-based); Claude Code selects and submits at once.
    fn pick_option(&self, n: usize) {
        if let Some(key) = option_key(n) {
            self.client.send_input(self.term, key.to_vec());
        }
    }

    fn interrupt(&self) {
        self.client.send_input(self.term, interrupt_bytes().to_vec());
    }

    fn render_toolbar(&self, lang: Language, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let palette = crate::theme::palette(settings::get(cx).theme);
        let badge = self.agent.as_ref().and_then(badge_for);
        let state = badge.as_ref().map(|b| {
            let label = tr(
                lang,
                match b.kind {
                    BadgeKind::Working => Tr::AgentWorking,
                    BadgeKind::Waiting => Tr::AgentWaiting,
                    BadgeKind::Done | BadgeKind::SeenDone => Tr::AgentDone,
                    BadgeKind::Failed => Tr::AgentFailed,
                },
            );
            let color = badge_color(b.kind, false, &theme, palette);
            h_flex()
                .flex_shrink_0()
                .gap_1()
                .items_center()
                .child(div().size(px(7.)).rounded_full().bg(color))
                .child(div().text_size(px(12.)).text_color(color).child(label))
        });
        let detail = badge
            .as_ref()
            .filter(|b| !matches!(b.kind, BadgeKind::Done | BadgeKind::SeenDone))
            .and_then(|b| b.detail.clone());
        let model = self
            .agent
            .as_ref()
            .and_then(|a| sidebar_model(a.model.as_deref(), None));
        h_flex()
            .w_full()
            .h(px(TOOLBAR_H))
            .flex_shrink_0()
            .px_2()
            .gap_2()
            .items_center()
            .bg(rgb(palette.panel))
            .border_b_1()
            .border_color(rgb(palette.border))
            .child(agent_icon_element(AgentKind::Claude, 14., theme.foreground, theme.muted_foreground))
            .children(state)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(rgb(palette.muted))
                    .children(detail),
            )
            .children(model.map(|model| {
                div()
                    .flex_shrink_0()
                    .rounded_sm()
                    .px_1()
                    .text_size(px(11.))
                    .text_color(rgb(palette.muted))
                    .bg(theme.foreground.opacity(0.08))
                    .child(model)
            }))
            .child(
                Button::new(("chat-to-terminal", self.term))
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(Ic::SquareTerminal).size(px(12.)))
                    .label(tr(lang, Tr::ChatTerminal))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.switch_to_terminal(window, cx))),
            )
            .into_any_element()
    }

    /// The message area: the conversation list, or the empty state.
    fn render_body(&self, lang: Language, cx: &mut Context<Self>) -> AnyElement {
        let palette = crate::theme::palette(settings::get(cx).theme);
        let count = self.snapshot.as_ref().map_or(0, |s| s.transcript.items.len());
        let base = div().id(("chat-body", self.term)).flex_1().min_h_0().w_full().relative();
        if count == 0 {
            return base
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w_full()
                        .max_w(px(COLUMN_W))
                        .p(px(16.))
                        .flex()
                        .justify_center()
                        .text_size(px(13.))
                        .text_color(rgb(palette.muted))
                        .child(tr(lang, Tr::ChatEmpty)),
                )
                .into_any_element();
        }
        let owner = cx.weak_entity();
        let rows = list(self.list.clone(), move |ix, _, cx| {
            let Some(owner) = owner.upgrade() else { return div().into_any_element() };
            let pane = owner.read(cx);
            let Some(snap) = pane.snapshot.clone() else { return div().into_any_element() };
            let Some(item) = snap.transcript.items.get(ix) else { return div().into_any_element() };
            let env = RowEnv {
                theme: cx.theme(),
                palette: crate::theme::palette(settings::get(cx).theme),
                lang: settings::language(cx),
                owner: owner.downgrade(),
                agent_state: pane.agent.as_ref().map(|a| a.state),
                model: snap.transcript.model.as_deref(),
                expanded: &pane.expanded,
                show_all: &pane.show_all,
            };
            let turn_start = snap.turn_starts.get(ix).copied().unwrap_or(false);
            render_row(item, ix, ix + 1 == snap.transcript.items.len(), turn_start, &env)
        })
        .size_full();
        let jump = rows::show_jump(self.following, count).then(|| {
            div().absolute().bottom(px(12.)).right(px(20.)).child(
                Button::new(("chat-jump", self.term))
                    .small()
                    .icon(Icon::new(Ic::ArrowDown).size(px(12.)))
                    .label(tr(lang, Tr::ChatJumpToEnd))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.jump_to_end(cx))),
            )
        });
        base.child(rows).children(jump).into_any_element()
    }

    fn render_live_strip(&self, detail: Option<String>, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let palette = crate::theme::palette(settings::get(cx).theme);
        let color = theme.primary;
        let size = Size::Size(px(12.));
        h_flex()
            .w_full()
            .max_w(px(COLUMN_W))
            .px_2()
            .pb_1()
            .gap_1p5()
            .items_center()
            .text_size(px(12.))
            .text_color(rgb(palette.muted))
            .child(Spin::new("chat-live-spin", SPIN_PERIOD, move |fraction| {
                Icon::new(Ic::LoaderCircle)
                    .with_size(size)
                    .text_color(color)
                    .transform(Transformation::rotate(percentage(fraction)))
                    .into_any_element()
            }))
            .child(div().min_w_0().truncate().children(detail))
            .into_any_element()
    }

    /// Warning card shown while Claude waits for a permission. `tool` is the pending tool as
    /// (name, summary) when the transcript knows it; otherwise `fallback` (the hook detail) is shown.
    fn render_permission_card(
        &self,
        tool: Option<(&str, &str)>,
        fallback: Option<String>,
        lang: Language,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let body: Option<String> = match tool {
            Some((name, summary)) if summary.trim().is_empty() => Some(name.to_string()),
            Some((name, summary)) => Some(format!("{name}: {summary}")),
            None => fallback,
        };
        let term = self.term;
        v_flex()
            .w_full()
            .max_w(px(COLUMN_W))
            .gap_2()
            .p(px(10.))
            .rounded(px(8.))
            .bg(theme.background.blend(theme.warning.opacity(0.12)))
            .border_1()
            .border_color(theme.warning.opacity(0.35))
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(theme.foreground)
                    .child(tr(lang, Tr::ChatNeedsYou)),
            )
            .children(body.map(|text| {
                div().text_size(px(12.)).text_color(theme.muted_foreground).line_clamp(4).child(text)
            }))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new(("chat-allow", term))
                            .primary()
                            .small()
                            .label(tr(lang, Tr::ChatAllow))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, _| this.answer(PermissionChoice::Allow))),
                    )
                    .child(
                        Button::new(("chat-deny", term))
                            .ghost()
                            .small()
                            .label(tr(lang, Tr::ChatDeny))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, _| this.answer(PermissionChoice::Deny))),
                    )
                    .child(
                        Button::new(("chat-open-terminal", term))
                            .ghost()
                            .small()
                            .label(tr(lang, Tr::ChatOpenTerminal))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.switch_to_terminal(window, cx)
                            })),
                    ),
            )
            .into_any_element()
    }

    /// Warning card shown while Claude asks a question (AskUserQuestion).
    fn render_question_card(&self, questions: &[Question], lang: Language, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let term = self.term;
        let mode = question_mode(questions);
        let mut card = v_flex()
            .w_full()
            .max_w(px(COLUMN_W))
            .gap_2()
            .p(px(10.))
            .rounded(px(8.))
            .bg(theme.background.blend(theme.warning.opacity(0.12)))
            .border_1()
            .border_color(theme.warning.opacity(0.35))
            .child(div().text_size(px(13.)).text_color(theme.foreground).child(tr(lang, Tr::ChatClaudeAsks)));
        for (qi, q) in questions.iter().enumerate() {
            let mut block = v_flex().w_full().gap_1();
            if let Some(header) = &q.header {
                block = block.child(
                    div().text_size(px(11.)).text_color(theme.muted_foreground).child(header.to_uppercase()),
                );
            }
            block = block.child(div().text_size(px(13.)).text_color(theme.foreground).child(q.question.clone()));
            if mode == QuestionMode::TerminalOnly || qi > 0 {
                block = block.children(q.options.iter().enumerate().map(|(i, o)| {
                    div()
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .child(match &o.description {
                            Some(d) => format!("{}. {} \u{2014} {d}", i + 1, o.label),
                            None => format!("{}. {}", i + 1, o.label),
                        })
                }));
            } else {
                block = block.child(v_flex().w_full().gap_1().children(q.options.iter().enumerate().map(|(i, o)| {
                    let n = i + 1;
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            Button::new(("chat-question-option", term as usize * 16 + n))
                                .ghost()
                                .small()
                                .label(format!("{n}. {}", o.label))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, _| this.pick_option(n))),
                        )
                        .children(o.description.clone().map(|d| {
                            div().min_w_0().text_size(px(11.5)).text_color(theme.muted_foreground).child(d)
                        }))
                })));
            }
            card = card.child(block);
        }
        let mut actions = h_flex().gap_2().flex_wrap();
        let terminal_label = if mode == QuestionMode::Buttons { Tr::ChatOther } else { Tr::ChatAnswerInTerminal };
        actions = actions.child(
            Button::new(("chat-question-terminal", term))
                .ghost()
                .small()
                .label(tr(lang, terminal_label))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.switch_to_terminal(window, cx))),
        );
        actions = actions.child(
            Button::new(("chat-question-cancel", term))
                .ghost()
                .small()
                .label(tr(lang, Tr::ChatCancel))
                .on_click(cx.listener(|this, _: &ClickEvent, _, _| this.answer(PermissionChoice::Deny))),
        );
        card.child(actions).into_any_element()
    }

    fn render_composer(&self, working: bool, lang: Language, cx: &mut Context<Self>) -> AnyElement {
        let palette = crate::theme::palette(settings::get(cx).theme);
        let term = self.term;
        let can_send = should_send(self.input.read(cx).value().as_ref());
        h_flex()
            .w_full()
            .max_w(px(COLUMN_W))
            .gap_2()
            .p_2()
            .items_end()
            .rounded(px(10.))
            .border_1()
            .border_color(rgb(palette.border))
            .bg(rgb(palette.panel))
            .child(div().flex_1().min_w_0().child(Textarea::new(&self.input).appearance(false).bordered(false)))
            .when(working, |row| {
                row.child(
                    Button::new(("chat-stop", term))
                        .ghost()
                        .small()
                        .label(tr(lang, Tr::ChatStop))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, _| this.interrupt())),
                )
            })
            .child(
                Button::new(("chat-send", term))
                    .primary()
                    .small()
                    .icon(Icon::new(Ic::ArrowUp).size(px(14.)))
                    .tooltip(tr(lang, Tr::ChatSend))
                    .disabled(!can_send)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.send(window, cx))),
            )
            .into_any_element()
    }
}

impl Render for ChatPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = settings::language(cx);
        let theme = cx.theme().clone();
        let badge = self.agent.as_ref().and_then(badge_for);
        let kind = badge.as_ref().map(|b| b.kind);
        let detail = badge.and_then(|b| b.detail);
        let working = kind == Some(BadgeKind::Working);
        let waiting = kind == Some(BadgeKind::Waiting);
        let toolbar = self.render_toolbar(lang, cx);
        let body = self.render_body(lang, cx);
        let live = working.then(|| self.render_live_strip(detail.clone(), cx));
        let snap = self.snapshot.clone();
        let tool = snap.as_ref().and_then(|s| s.transcript.last_pending_tool()).map(|t| (t.name.as_str(), t.summary.as_str()));
        let questions = snap.as_ref().and_then(|s| match s.transcript.last_pending_tool().map(|t| &t.detail) {
            Some(ToolDetail::Question(qs)) => Some(qs.clone()),
            _ => None,
        });
        let card = waiting.then(|| match &questions {
            Some(qs) => self.render_question_card(qs, lang, cx),
            None => self.render_permission_card(tool, detail, lang, cx),
        });
        let composer = self.render_composer(working, lang, cx);
        v_flex()
            .id(("chat-pane", self.term))
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(theme.background)
            .child(toolbar)
            .child(body)
            .child(
                v_flex()
                    .w_full()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .px_3()
                    .pb_3()
                    .children(live)
                    .children(card)
                    .child(composer),
            )
    }
}
