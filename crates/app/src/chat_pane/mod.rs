//! Chat view of a Claude Code terminal pane: toolbar, message body, live strip, permission card
//! and composer. The `claude` CLI keeps running in the PTY; the chat only reads its status and
//! types into it like the user would.

mod ask;
mod clip;
mod feed;
mod images;
mod logic;
mod md_links;
mod pending;
mod render_rows;
mod rows;
mod slash;
mod viewer;

use std::cell::Cell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName as Ic;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp, Position, Textarea, TextareaState,
};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Size, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, ClickEvent, MouseButton, MouseUpEvent, Pixels, canvas, Context, Entity, ExternalPaths, Focusable as _, FollowMode,
    Image, InteractiveElement as _, IntoElement, StatefulInteractiveElement as _, ListAlignment, ListState, ObjectFit, PathPromptOptions, StyledImage as _,
    SharedString, Task, img, list,
   
    ParentElement as _, Render, Styled as _, Subscription, Transformation, WeakEntity, Window, div, percentage,
    FocusHandle, FontWeight, ScrollHandle, px, rgb, rgba,
};
use sich_proto::{AgentKind, AgentStatus, TermId};

use crate::agent_badge::{BadgeKind, agent_icon_element, badge_color, badge_for};
use crate::app_view::AppView;
use crate::daemon_client::DaemonPool;
use crate::chat::{ChatImage, ClaudeDefaults, DefaultsCache, Question, ToolDetail};
use crate::paste_image;
use crate::i18n::{Language, Tr, tr};
use crate::settings;
use crate::spin::Spin;
use crate::view::TerminalView;

use ask::AskPill;
use pending::PendingMsg;
use slash::{EnterAction, Picker, SlashCommand, SlashPlan};
use feed::{Feed, FeedInput, Snapshot, Update};
use images::file_dims;
use render_rows::{RowEnv, render_row};
use viewer::{ATTACHMENT_H, Viewer, attachment_chip_width};

pub use logic::{
    ComposerAction, PaneMode, PermissionChoice, chat_available, composer_action, effective_mode, interrupt_bytes,
    permission_keys, should_send,
};
use logic::{
    EFFORT_CHOICES, KEY_STEP_DELAY, KeyStep, MODEL_CHOICES, QuestionDraft, QuestionMode, Attachment, attachment_name, attachment_token, cursor_after_removal, retain_present, strip_tokens, token_insertion, token_removal_range, chip_effort, chip_model,
    compose_message, current_effort_choice, current_model_choice, effort_command, is_image_path,
    last_effort_command, last_model_command_after_reply, model_command, option_key, pickers_enabled, question_mode,
    answer_steps, answers_complete,
};

#[derive(Debug, PartialEq, Eq)]
enum ComposerButton {
    Send,
    Stop,
}

fn composer_button(working: bool, can_send: bool) -> ComposerButton {
    if working && !can_send { ComposerButton::Stop } else { ComposerButton::Send }
}

/// Width of the centered content column (messages and composer).
const COLUMN_W: f32 = 760.;
/// Height of one line of the composer's textarea (its padding included).
const COMPOSER_LINE_H: f32 = 32.;
const TOOLBAR_H: f32 = 30.;
const SPIN_PERIOD: Duration = Duration::from_millis(1000);
/// How often the transcript file is polled while the chat is shown.
const POLL_INTERVAL: Duration = Duration::from_millis(400);

/// The "opened in the terminal" line above the composer goes away by itself after this long.
const HINT_TTL: Duration = Duration::from_secs(120);
/// The slash command folders are looked at again at most this often while typing a command.
const SLASH_RESCAN: Duration = Duration::from_secs(3);
/// Height cap of the slash suggestion list.
const SLASH_POPUP_H: f32 = 280.;

/// How long the card stays disabled after its answer was typed (the transcript catches up).
const ANSWER_SETTLE: Duration = Duration::from_secs(3);

/// Choices made in the card of the pending AskUserQuestion; dropped when the tool changes.
struct QuestionCard {
    /// The pending tool's id.
    key: String,
    questions: Vec<Question>,
    drafts: Vec<QuestionDraft>,
    /// One "Other" text field per question, created when the row is first selected.
    inputs: Vec<Option<Entity<InputState>>>,
    _subs: Vec<Subscription>,
    /// The answer keys are being typed into the terminal.
    sending: bool,
}

impl QuestionCard {
    fn new(key: String, questions: Vec<Question>) -> Self {
        let n = questions.len();
        Self {
            key,
            questions,
            drafts: vec![QuestionDraft::default(); n],
            inputs: vec![None; n],
            _subs: Vec::new(),
            sending: false,
        }
    }
}

/// One entry of a toolbar picker dropdown.
struct PickerItem {
    label: String,
    checked: bool,
    command: Option<String>,
    separator_before: bool,
}

pub struct ChatPane {
    term: TermId,
    app: WeakEntity<AppView>,
    links: std::cell::RefCell<md_links::Cache>,
    link_menu: Option<crate::link_menu::LinkMenu>,
    view: Entity<TerminalView>,
    client: DaemonPool,
    agent: Option<AgentStatus>,
    input: Entity<TextareaState>,
    _input_sub: Subscription,
    list: ListState,
    /// Latest conversation from the background poller.
    snapshot: Option<Arc<Snapshot>>,
    /// The user's saved model/effort from Claude's settings, kept fresh by the poller.
    defaults: ClaudeDefaults,
    /// Thinking blocks, tool cards and command outputs the user toggled away from their default
    /// state (by item key); the default is the `chat_expand_all` setting.
    expanded: HashSet<String>,
    /// Tool results shown in full (by tool key).
    show_all: HashSet<String>,
    /// The `chat_expand_all` value the rows were last measured with.
    expand_all: bool,
    /// Files attached to the next message (paths are typed into the prompt on send).
    /// Files attached to the composer, each with the token that stands for it in the text.
    attachments: Vec<Attachment>,
    /// Number of the last attachment token handed out (reset when the composer is emptied).
    attachment_counter: usize,
    /// The open image viewer (lightbox) and the handle that keeps the keyboard while it is open.
    viewer: Option<Viewer>,
    viewer_focus: FocusHandle,
    /// The list follows the tail (the user has not scrolled up).
    following: bool,
    /// Dropped (and so cancelled) when the pane leaves chat mode.
    poller: Option<Task<()>>,
    question_card: Option<QuestionCard>,
    /// Key of the row whose copy button shows the check mark, and the timer that resets it.
    copied: Option<String>,
    copied_timer: Option<Task<()>>,
    /// Code block whose copy button flashes (`rows::code_copy_id`).
    copied_code: Option<String>,
    copied_code_timer: Option<Task<()>>,
    /// The "ask about selection" pill, when a selection was just made in the message list.
    ask: Option<AskPill>,
    /// A left press began in the message list (the selection to check on release started there).
    /// Where the left button went down in the message list (window coords), while it is held.
    press_in_body: Option<(f32, f32)>,
    /// Window bounds of the message list, painted last frame (pill placement).
    body_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Messages sent from the chat that the transcript does not show yet.
    pending: Vec<PendingMsg>,
    next_pending_id: u64,
    /// Built-in slash commands plus the skills and custom commands found on disk.
    catalog: Vec<SlashCommand>,
    discovery: Arc<Mutex<slash::DiscoveryCache>>,
    slash_scan: Option<Task<()>>,
    slash_scanned_at: Option<Instant>,
    /// Highlighted suggestion.
    slash_sel: usize,
    /// The composer text for which Esc closed the suggestions (they return once it changes).
    slash_dismissed: Option<String>,
    slash_scroll: ScrollHandle,
    /// A one-line note above the composer (a command opened in the terminal, a picker to use).
    note: Option<(String, Instant)>,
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
            InputEvent::Change => {
                this.on_composer_change(cx);
                cx.notify();
            }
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
                pane.hide_ask(cx);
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
            links: Default::default(),
            link_menu: None,
            snapshot: None,
            defaults: ClaudeDefaults::default(),
            expanded: HashSet::new(),
            show_all: HashSet::new(),
            expand_all: settings::get(cx).chat_expand_all,
            attachments: Vec::new(),
            attachment_counter: 0,
            viewer: None,
            viewer_focus: cx.focus_handle(),
            following: true,
            poller: None,
            question_card: None,
            copied: None,
            copied_timer: None,
            copied_code: None,
            copied_code_timer: None,
            ask: None,
            press_in_body: None,
            body_bounds: Rc::new(Cell::new(Bounds::default())),
            pending: Vec::new(),
            next_pending_id: 0,
            catalog: slash::builtin_catalog(),
            discovery: Arc::new(Mutex::new(slash::DiscoveryCache::default())),
            slash_scan: None,
            slash_scanned_at: None,
            slash_sel: 0,
            slash_dismissed: None,
            slash_scroll: ScrollHandle::new(),
            note: None,
        };
        pane.set_active(true, cx);
        pane
    }

    /// Called by the app on every status change of the terminal.
    pub fn set_agent(&mut self, agent: Option<AgentStatus>, cx: &mut Context<Self>) {
        if self.agent != agent {
            if agent.is_none() {
                self.pending.clear();
            }
            self.agent = agent;
            cx.notify();
        }
    }

    /// The transcript is polled only while the pane shows the chat.
    /// Returns true on the transition into chat mode.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) -> bool {
        if !active {
            self.poller = None;
        } else if self.poller.is_none() {
            self.start_poller(cx);
            return true;
        }
        false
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
            let mut defaults_cache = DefaultsCache::default();
            loop {
                let Ok(input) = this.update(cx, |pane, cx| pane.feed_input(&claude_dir, cx)) else { break };
                let dir = claude_dir.clone();
                let (next, update, cache, defaults) = cx
                    .background_executor()
                    .spawn(async move {
                        let update = feed.step(&input);
                        let mut cache = defaults_cache;
                        let defaults = dir.as_deref().and_then(|d| cache.refresh(d));
                        (feed, update, cache, defaults)
                    })
                    .await;
                feed = next;
                defaults_cache = cache;
                if let Some(defaults) = defaults
                    && this
                        .update(cx, |pane, cx| {
                            if pane.defaults != defaults {
                                pane.defaults = defaults;
                                cx.notify();
                            }
                        })
                        .is_err()
                {
                    break;
                }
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
        if let Some(snap) = &self.snapshot {
            pending::resolve(&mut self.pending, &snap.transcript.items);
        } else {
            self.pending.clear();
        }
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

    /// Types `text` into the terminal like a paste followed by Enter (after `SUBMIT_DELAY`).
    fn submit(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        if !self.view.update(cx, |view, cx| view.paste_text(text, cx)) {
            return false;
        }
        let (client, term) = (self.client.clone(), self.term);
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(crate::view::SUBMIT_DELAY).await;
            client.send_input(term, b"\r".to_vec());
        })
        .detach();
        true
    }

    /// Sends the attachments and the composer text, then clears both.
    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        self.sync_attachments(&text);
        if !should_send(&text, !self.attachments.is_empty()) {
            return;
        }
        let plan = if self.attachments.is_empty() { slash::slash_plan(&text, &self.catalog) } else { SlashPlan::Send };
        if let SlashPlan::OpenPicker(picker) = plan {
            self.point_to_picker(picker, window, cx);
            return;
        }
        let message = compose_message(&self.attachments, &text);
        if !self.submit(&message, cx) {
            return;
        }
        self.note = None;
        if pending::should_track(&text, !self.attachments.is_empty()) {
            self.next_pending_id += 1;
            self.pending.push(PendingMsg {
                id: self.next_pending_id,
                text: strip_tokens(&self.attachments, &text).trim().to_string(),
                images: self.attachments.iter().map(|a| a.path.clone()).collect(),
                sent_at_ms: pending::now_ms(),
            });
        }
        self.set_composer_text("", window, cx);
        if let SlashPlan::SendThenTerminal { command } = plan {
            let lang = settings::language(cx);
            let key = crate::shortcuts::label(crate::shortcuts::IS_MAC, true, "J");
            let text = tr(lang, Tr::ChatSlashOpenedInTerminal).replace("{cmd}", &command).replace("{key}", &key);
            self.note = Some((text, Instant::now()));
            self.switch_to_terminal(window, cx);
        }
        cx.notify();
    }

    /// `/model` and `/effort` without arguments are not typed into Claude's dialog: the toolbar
    /// picker does the same job, so the composer is cleared and a note points to it.
    fn point_to_picker(&mut self, picker: Picker, window: &mut Window, cx: &mut Context<Self>) {
        let lang = settings::language(cx);
        let key = if !pickers_enabled(self.agent.as_ref().map(|a| a.state)) {
            Tr::ChatPickersBusy
        } else {
            match picker {
                Picker::Model => Tr::ChatSlashPickModel,
                Picker::Effort => Tr::ChatSlashPickEffort,
            }
        };
        self.note = Some((tr(lang, key).to_string(), Instant::now()));
        self.set_composer_text("", window, cx);
    }

    // ---- slash command suggestions ----

    /// The suggestions for the current composer text (empty when Esc closed them).
    fn slash_items(&self, cx: &App) -> Vec<SlashCommand> {
        let text = self.input.read(cx).value().to_string();
        if self.slash_dismissed.as_deref() == Some(text.as_str()) {
            return Vec::new();
        }
        slash::suggestions(&self.catalog, &text).into_iter().cloned().collect()
    }

    // Textarea's set_value suppresses InputEvent::Change. Also check before rendering or sending.
    fn sync_attachments(&mut self, text: &str) {
        retain_present(&mut self.attachments, text);
        if text.is_empty() {
            self.attachment_counter = 0;
        }
    }

    fn on_composer_change(&mut self, cx: &mut Context<Self>) {
        self.slash_sel = 0;
        self.slash_scroll.scroll_to_item(0);
        let text = self.input.read(cx).value();
        self.sync_attachments(&text);
        let starts_with_slash = text.starts_with('/');
        if starts_with_slash {
            self.ensure_slash_scan(cx);
        }
    }

    fn cwd(&self, cx: &App) -> Option<PathBuf> {
        let root = self
            .app
            .upgrade()
            .and_then(|app| app.read(cx).ctx_ui.view(self.term).and_then(|view| view.root.clone()));
        root.or_else(|| self.snapshot.as_ref().and_then(|s| s.transcript.cwd.clone()))
    }

    fn open_link(&mut self, href: &str, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = md_links::decode_path_href(href) {
            let Some(kind) = crate::path_links::kind_of(&path) else { return };
            let app = self.app.clone();
            let focus = window.focused(cx).unwrap_or_else(|| self.input.read(cx).focus_handle(cx));
            self.link_menu = Some(crate::link_menu::LinkMenu::open(
                path, kind, event.position(), focus,
                move |path, window, cx| {
                    let _ = app.update(cx, |app, cx| app.open_file_tab(path, false, window, cx));
                },
                |pane| pane.link_menu = None, window, cx,
            ));
            cx.notify();
        } else if crate::links::is_allowed(href) {
            cx.open_url(href);
        }
    }

    /// Looks for skills and custom commands on a background thread (at most every few seconds).
    fn ensure_slash_scan(&mut self, cx: &mut Context<Self>) {
        if self.slash_scan.is_some() || self.slash_scanned_at.is_some_and(|at| at.elapsed() < SLASH_RESCAN) {
            return;
        }
        self.slash_scanned_at = Some(Instant::now());
        let cwd = self.cwd(cx);
        let (claude_dir, cache) = (crate::chat::claude_dir(), self.discovery.clone());
        self.slash_scan = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    let mut cache = cache.lock().ok()?;
                    cache.refresh(claude_dir.as_deref(), cwd.as_deref())
                })
                .await;
            let _ = this.update(cx, |pane, cx| {
                if let Some(found) = found {
                    pane.catalog = slash::merge_catalog(found);
                }
                pane.slash_scan = None;
                cx.notify();
            });
        }));
    }

    fn slash_move(&mut self, down: bool, cx: &mut Context<Self>) {
        let len = self.slash_items(cx).len();
        self.slash_sel = slash::step_selection(self.slash_sel, len, down);
        self.slash_scroll.scroll_to_item(self.slash_sel);
        cx.notify();
    }

    /// Replaces the composer text and puts the cursor at its end.
    fn set_composer_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let end = text.encode_utf16().count() as u32;
        self.input.update(cx, |input, cx| {
            input.set_value(text.to_owned(), window, cx);
            input.set_cursor_position(Position::new(0, end), window, cx);
        });
        self.on_composer_change(cx);
        cx.notify();
    }

    fn slash_apply(&mut self, action: EnterAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            EnterAction::Send => self.send(window, cx),
            EnterAction::Complete(text) => self.set_composer_text(&text, window, cx),
            EnterAction::CompleteAndSend(text) => {
                self.set_composer_text(&text, window, cx);
                self.send(window, cx);
            }
        }
    }

    /// Enter while the suggestions are open.
    fn slash_enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.slash_items(cx);
        let selected = items.get(self.slash_sel.min(items.len().saturating_sub(1)));
        let text = self.input.read(cx).value().to_string();
        let action = slash::enter_action(&text, selected);
        self.slash_apply(action, window, cx);
    }

    /// Tab while the suggestions are open: complete without sending.
    fn slash_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.slash_items(cx);
        if let Some(cmd) = items.get(self.slash_sel.min(items.len().saturating_sub(1))) {
            self.set_composer_text(&slash::completion_text(cmd), window, cx);
        }
    }

    fn slash_dismiss(&mut self, cx: &mut Context<Self>) {
        self.slash_dismissed = Some(self.input.read(cx).value().to_string());
        cx.notify();
    }

    /// Runs a slash command from a toolbar picker (only while Claude is not working).
    fn run_command(&mut self, command: Option<String>, cx: &mut Context<Self>) {
        let enabled = pickers_enabled(self.agent.as_ref().map(|a| a.state));
        if let Some(command) = command.filter(|_| enabled) {
            self.submit(&command, cx);
        }
    }

    /// Attaches the files (skipping ones already attached) and puts their tokens into the text at
    /// the caret, one after another.
    fn add_files(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        for path in paths {
            if self.attachments.iter().any(|a| a.path == path) {
                continue;
            }
            self.attachment_counter += 1;
            let token = attachment_token(self.attachment_counter, &path);
            let (text, cursor) = {
                let input = self.input.read(cx);
                (input.value(), input.cursor())
            };
            let (piece, back) = token_insertion(&text, cursor, &token);
            self.attachments.push(Attachment { token, path });
            self.input.update(cx, |input, cx| {
                input.insert(piece, window, cx);
                if back > 0 {
                    let caret = input.cursor() - back;
                    input.set_selected_range(caret..caret, cx);
                }
            });
        }
        self.sync_attachments(&self.input.read(cx).value());
        cx.notify();
    }

    /// Removes a chip together with its token (and the extra space around it) from the composer.
    fn remove_attachment(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.attachments.len() {
            return;
        }
        let token = self.attachments.remove(ix).token;
        while let Some(range) = token_removal_range(&self.input.read(cx).value(), &token) {
            self.input.update(cx, |input, cx| {
                let cursor = cursor_after_removal(input.cursor(), &range);
                input.set_selected_range(range, cx);
                input.replace("", window, cx);
                input.set_selected_range(cursor..cursor, cx);
            });
        }
        self.sync_attachments(&self.input.read(cx).value());
        cx.notify();
    }

    /// Opens the native file picker and attaches the chosen files.
    fn pick_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: None });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update_in(cx, |this, window, cx| this.add_files(paths, window, cx));
            }
        })
        .detach();
    }

    /// Saves a pasted clipboard image off the UI thread and attaches the file.
    fn attach_clipboard_image(&mut self, image: Image, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move { paste_image::save(&image, &paste_image::paste_dir(), paste_image::now_ms()) })
                .await;
            match saved {
                Ok(path) => {
                    let _ = this.update_in(cx, |this, window, cx| this.add_files(vec![path], window, cx));
                }
                Err(e) => tracing::warn!("cannot attach the clipboard image: {e}"),
            }
        })
        .detach();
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

    /// Keeps the card state in step with the pending question tool (`None` when there is none).
    fn sync_question_card(&mut self, pending: Option<(&str, &[Question])>) {
        match pending {
            None => self.question_card = None,
            Some((key, questions)) => {
                if self.question_card.as_ref().is_none_or(|c| c.key != key) {
                    self.question_card = Some(QuestionCard::new(key.to_string(), questions.to_vec()));
                }
            }
        }
    }

    fn question_sending(&self) -> bool {
        self.question_card.as_ref().is_none_or(|c| c.sending)
    }

    /// Creates the "Other" text field of question `qi` and focuses it.
    fn ensure_other_input(&mut self, qi: usize, window: &mut Window, cx: &mut Context<Self>) {
        let lang = settings::language(cx);
        let Some(card) = self.question_card.as_mut() else { return };
        let Some(slot) = card.inputs.get_mut(qi) else { return };
        let input = match slot {
            Some(input) => input.clone(),
            None => {
                let input =
                    cx.new(|cx| InputState::new(window, cx).placeholder(tr(lang, Tr::ChatOtherPlaceholder)));
                let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { .. } => this.submit_answer(cx),
                    _ => {}
                });
                card.inputs[qi] = Some(input.clone());
                card._subs.push(sub);
                input
            }
        };
        input.focus_handle(cx).focus(window, cx);
    }

    /// Option `i` (0-based) of question `qi` was clicked.
    fn question_pick(&mut self, qi: usize, i: usize, cx: &mut Context<Self>) {
        if self.question_sending() {
            return;
        }
        let Some(card) = self.question_card.as_mut() else { return };
        let Some(q) = card.questions.get(qi) else { return };
        if q.multi_select {
            card.drafts[qi].toggle(i);
        } else if question_mode(&card.questions) == QuestionMode::Instant {
            card.sending = true;
            self.pick_option(i + 1);
            self.settle_question_card(cx);
        } else {
            card.drafts[qi].select(i);
        }
        cx.notify();
    }

    /// The "Other" row of question `qi` was clicked.
    fn question_pick_other(&mut self, qi: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.question_sending() {
            return;
        }
        let Some(card) = self.question_card.as_mut() else { return };
        let Some(q) = card.questions.get(qi) else { return };
        let draft = &mut card.drafts[qi];
        if q.multi_select {
            draft.toggle_other();
        } else {
            draft.select_other();
        }
        if draft.other_on {
            self.ensure_other_input(qi, window, cx);
        }
        cx.notify();
    }

    /// Current answers of the card (`None` for questions not answered yet).
    fn question_answers(&self, cx: &App) -> Vec<Option<logic::QuestionAnswer>> {
        let Some(card) = &self.question_card else { return Vec::new() };
        card.questions
            .iter()
            .zip(&card.drafts)
            .zip(&card.inputs)
            .map(|((q, draft), input)| {
                let text = input.as_ref().map(|i| i.read(cx).value().to_string()).unwrap_or_default();
                draft.answer(q, &text)
            })
            .collect()
    }

    /// Types the chosen answers into the terminal, one key step at a time.
    fn submit_answer(&mut self, cx: &mut Context<Self>) {
        if self.question_sending() {
            return;
        }
        let answers = self.question_answers(cx);
        let Some(card) = self.question_card.as_mut() else { return };
        if !answers_complete(&card.questions, &answers) {
            return;
        }
        let answers: Vec<_> = answers.into_iter().flatten().collect();
        let Some(steps) = answer_steps(&card.questions, &answers) else { return };
        card.sending = true;
        let (client, term) = (self.client.clone(), self.term);
        cx.spawn(async move |this, cx| {
            for (ix, step) in steps.into_iter().enumerate() {
                if ix > 0 {
                    cx.background_executor().timer(KEY_STEP_DELAY).await;
                }
                match step {
                    KeyStep::Bytes(bytes) => client.send_input(term, bytes),
                    KeyStep::Paste(text) => {
                        let sent = this.update(cx, |pane, cx| pane.view.update(cx, |v, cx| v.paste_text(&text, cx)));
                        if sent.is_err() {
                            return;
                        }
                    }
                }
            }
            let _ = this.update(cx, |pane, cx| pane.settle_question_card(cx));
        })
        .detach();
        cx.notify();
    }

    /// Re-enables the card after a pause, in case the answer did not close the question.
    fn settle_question_card(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ANSWER_SETTLE).await;
            let _ = this.update(cx, |pane, cx| {
                if let Some(card) = pane.question_card.as_mut() {
                    card.sending = false;
                }
                cx.notify();
            });
        })
        .detach();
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
        let pickers = self.render_pickers(lang, cx);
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
            .children(pickers)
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

    /// The model and effort dropdowns of the toolbar. Picking one types the slash command into
    /// the terminal; they are disabled while Claude works or waits.
    fn render_pickers(&self, lang: Language, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let enabled = pickers_enabled(self.agent.as_ref().map(|a| a.state));
        let (ctx_name, ctx_id, ctx_effort) = self
            .app
            .upgrade()
            .and_then(|app| {
                app.read(cx).ctx_ui.view(self.term).map(|v| (v.model_name.clone(), v.model_id.clone(), v.effort.clone()))
            })
            .unwrap_or_default();
        let hook_model = self.agent.as_ref().and_then(|a| a.model.clone());
        let items: &[crate::chat::ChatItem] = self.snapshot.as_ref().map_or(&[], |s| &s.transcript.items);
        // A `/model` typed after the last reply is not in the transcript yet.
        let transcript_model = last_model_command_after_reply(items)
            .or_else(|| self.snapshot.as_ref().and_then(|s| s.transcript.model.clone()));
        let model_text = chip_model(
            hook_model.as_deref(),
            ctx_name.as_deref(),
            ctx_id.as_deref(),
            transcript_model.as_deref(),
            self.defaults.model.as_deref(),
        );
        let effort = chip_effort(
            ctx_effort.as_deref(),
            last_effort_command(items).as_deref(),
            self.defaults.effort_level.as_deref(),
        );
        let raw_model = [hook_model.as_deref(), ctx_id.as_deref(), transcript_model.as_deref(), self.defaults.model.as_deref()]
            .into_iter()
            .flatten()
            .find(|m| !m.trim().is_empty());
        let current_model = current_model_choice(raw_model).or_else(|| current_model_choice(model_text.as_deref()));
        let model_items = MODEL_CHOICES
            .iter()
            .map(|c| PickerItem {
                label: if c.alias == "default" { tr(lang, Tr::ChatModelDefault).to_string() } else { c.label.to_string() },
                checked: current_model == Some(c.alias),
                command: model_command(c.alias),
                separator_before: c.alias == "default",
            })
            .collect();
        let current_effort = current_effort_choice(effort.as_deref());
        let effort_items = EFFORT_CHOICES
            .iter()
            .map(|c| PickerItem {
                label: if c.alias == "auto" { tr(lang, Tr::ChatEffortAuto).to_string() } else { c.label.to_string() },
                checked: current_effort == Some(c.alias),
                command: effort_command(c.alias),
                separator_before: c.alias == "auto",
            })
            .collect();
        let model_text = model_text.unwrap_or_else(|| tr(lang, Tr::ChatModelDefault).to_string());
        let effort_text = effort.unwrap_or_else(|| tr(lang, Tr::ChatEffortAuto).to_string());
        let tip = |normal: Tr| if enabled { tr(lang, normal) } else { tr(lang, Tr::ChatPickersBusy) };
        vec![
            self.picker_button(("chat-model", self.term), model_text, tip(Tr::ChatModelTip), enabled, model_items, cx),
            self.picker_button(("chat-effort", self.term), effort_text, tip(Tr::ChatEffortTip), enabled, effort_items, cx),
        ]
    }

    #[allow(clippy::too_many_arguments)]
    fn picker_button(
        &self,
        id: (&'static str, TermId),
        label: String,
        tooltip: &'static str,
        enabled: bool,
        items: Vec<PickerItem>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let color = cx.theme().foreground;
        let button = Button::new(id)
            .ghost()
            .xsmall()
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .text_color(color)
                    .child(div().text_size(px(11.)).child(label))
                    .child(Icon::new(Ic::ChevronDown).size(px(11.))),
            )
            .tooltip(tooltip);
        if !enabled {
            return button.disabled(true).into_any_element();
        }
        let pane = cx.weak_entity();
        button
            .dropdown_menu(move |menu, _, _| {
                let mut menu = menu;
                for item in &items {
                    if item.separator_before {
                        menu = menu.separator();
                    }
                    let (pane, command) = (pane.clone(), item.command.clone());
                    menu = menu.item(PopupMenuItem::new(item.label.clone()).checked(item.checked).on_click(
                        move |_, _, cx| {
                            let _ = pane.update(cx, |pane, cx| pane.run_command(command.clone(), cx));
                        },
                    ));
                }
                menu
            })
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
        let cwd = self.cwd(cx);
        let rows = list(self.list.clone(), move |ix, _, cx| {
            let Some(owner) = owner.upgrade() else { return div().into_any_element() };
            let pane = owner.read(cx);
            let Some(snap) = pane.snapshot.clone() else { return div().into_any_element() };
            let Some(item) = snap.transcript.items.get(ix) else { return div().into_any_element() };
            let env = RowEnv {
                markdown: &|key, source| pane.links.borrow_mut().markdown(key, source, cwd.as_deref(), Instant::now()),
                theme: cx.theme(),
                palette: crate::theme::palette(settings::get(cx).theme),
                lang: settings::language(cx),
                owner: owner.downgrade(),
                agent_state: pane.agent.as_ref().map(|a| a.state),
                model: snap.transcript.model.as_deref(),
                expand_all: pane.expand_all,
                expanded: &pane.expanded,
                show_all: &pane.show_all,
                copied: pane.copied.as_deref(),
                copied_code: pane.copied_code.as_deref(),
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
        let bounds = self.body_bounds.clone();
        let measure = canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().size_full();
        let pill = self.render_ask_pill(lang, palette, cx);
        base.on_mouse_down(MouseButton::Left, cx.listener(Self::on_body_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_body_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, _| this.press_in_body = None))
            .child(measure)
            .child(rows)
            .children(jump)
            .children(pill)
            .into_any_element()
    }

    /// Messages sent but not in the transcript yet: dimmed bubbles above the composer (outside
    /// the list, so the tail-follow of the list is not disturbed).
    fn render_pending(&self, lang: Language, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.pending.is_empty() {
            return None;
        }
        let palette = crate::theme::palette(settings::get(cx).theme);
        let theme = cx.theme().clone();
        let queued = pending::is_queued(self.agent.as_ref().map(|a| a.state));
        let (icon, label) = if queued { (Ic::Clock, Tr::ChatQueued) } else { (Ic::LoaderCircle, Tr::ChatSending) };
        let rows = self.pending.iter().map(|m| {
            let files: Vec<String> = m.images.iter().map(|p| attachment_name(p)).collect();
            div()
                .w_full()
                .flex()
                .justify_end()
                .child(
                    v_flex()
                        .max_w(gpui_kit::relative(0.8))
                        .min_w_0()
                        .items_end()
                        .gap(px(2.))
                        .opacity(0.6)
                        .child(
                            v_flex()
                                .max_h(px(96.))
                                .overflow_hidden()
                                .gap_1()
                                .rounded(px(12.))
                                .px(px(12.))
                                .py(px(8.))
                                .bg(rgb(palette.hover))
                                .text_size(px(13.))
                                .text_color(theme.foreground)
                                .children((!m.text.is_empty()).then(|| div().child(m.text.clone())))
                                .children((!files.is_empty()).then(|| {
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .text_size(px(11.))
                                        .text_color(rgb(palette.muted))
                                        .child(Icon::new(Ic::Paperclip).size(px(11.)))
                                        .child(div().min_w_0().truncate().child(files.join(", ")))
                                })),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .text_size(px(11.))
                                .text_color(rgb(palette.muted))
                                .child(Icon::new(icon).size(px(11.)))
                                .child(tr(lang, label)),
                        ),
                )
        });
        Some(v_flex().w_full().max_w(px(COLUMN_W)).px_2().pb_1().gap_1().children(rows).into_any_element())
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

    /// A clickable option row: radio/checkbox icon, label and muted description.
    #[allow(clippy::too_many_arguments)]
    fn question_row(
        &self,
        id: (&'static str, usize),
        checkbox: bool,
        selected: bool,
        label: String,
        description: Option<String>,
        enabled: bool,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let icon = match (checkbox, selected) {
            (true, true) => Ic::SquareCheck,
            (true, false) => Ic::Square,
            (false, true) => Ic::CircleDot,
            (false, false) => Ic::Circle,
        };
        let icon_color = if selected { theme.primary } else { theme.muted_foreground };
        let hover = theme.foreground.opacity(0.07);
        h_flex()
            .id(id)
            .w_full()
            .gap_2()
            .px_2()
            .py_1()
            .items_center()
            .rounded(px(6.))
            .child(Icon::new(icon).size(px(14.)).text_color(icon_color))
            .child(div().flex_shrink_0().text_size(px(13.)).text_color(theme.foreground).child(label))
            .children(description.map(|d| {
                div().min_w_0().text_size(px(11.5)).text_color(theme.muted_foreground).child(d)
            }))
            .when(enabled, |row| {
                row.cursor_pointer().hover(move |s| s.bg(hover)).on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| on_click(this, window, cx),
                ))
            })
            .when(!enabled, |row| row.opacity(0.6))
            .into_any_element()
    }

    /// Warning card shown while Claude asks a question (AskUserQuestion).
    fn render_question_card(&self, questions: &[Question], lang: Language, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let term = self.term;
        let mode = question_mode(questions);
        let sending = self.question_card.as_ref().is_none_or(|c| c.sending);
        let enabled = !sending;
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
            if mode == QuestionMode::TerminalOnly {
                block = block.children(q.options.iter().enumerate().map(|(i, o)| {
                    div()
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .child(match &o.description {
                            Some(d) => format!("{}. {} \u{2014} {d}", i + 1, o.label),
                            None => format!("{}. {}", i + 1, o.label),
                        })
                }));
                card = card.child(block);
                continue;
            }
            let draft = self.question_card.as_ref().and_then(|c| c.drafts.get(qi)).cloned().unwrap_or_default();
            let input = self.question_card.as_ref().and_then(|c| c.inputs.get(qi)).cloned().flatten();
            let base = term as usize * 10_000 + qi * 100;
            let mut rows = v_flex().w_full().gap_0p5();
            for (i, o) in q.options.iter().enumerate() {
                let selected = if q.multi_select { draft.multi.contains(&i) } else { draft.single == Some(i) };
                rows = rows.child(self.question_row(
                    ("chat-question-option", base + i),
                    q.multi_select,
                    selected,
                    o.label.clone(),
                    o.description.clone(),
                    enabled,
                    move |this, _, cx| this.question_pick(qi, i, cx),
                    cx,
                ));
            }
            rows = rows.child(self.question_row(
                ("chat-question-option", base + q.options.len()),
                q.multi_select,
                draft.other_on,
                tr(lang, Tr::ChatOther).to_string(),
                None,
                enabled,
                move |this, window, cx| this.question_pick_other(qi, window, cx),
                cx,
            ));
            if draft.other_on && let Some(input) = input {
                let mut line = h_flex().w_full().gap_2().pl_7().pr_2().items_center().child(
                    div().flex_1().min_w_0().child(Input::new(&input).small().disabled(sending)),
                );
                if mode == QuestionMode::Instant {
                    let ready = enabled && answers_complete(questions, &self.question_answers(cx));
                    line = line.child(
                        Button::new(("chat-question-send", term))
                            .primary()
                            .small()
                            .icon(Icon::new(Ic::ArrowUp).size(px(14.)))
                            .tooltip(tr(lang, Tr::ChatSend))
                            .disabled(!ready)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit_answer(cx))),
                    );
                }
                rows = rows.child(line);
            }
            card = card.child(block.child(rows));
        }
        let mut actions = h_flex().gap_2().flex_wrap().items_center();
        if mode == QuestionMode::Form {
            let ready = enabled && answers_complete(questions, &self.question_answers(cx));
            actions = actions.child(
                Button::new(("chat-question-answer", term))
                    .primary()
                    .small()
                    .label(tr(lang, if sending { Tr::ChatAnswering } else { Tr::ChatAnswer }))
                    .disabled(!ready)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit_answer(cx))),
            );
        }
        let terminal_label = if mode == QuestionMode::TerminalOnly { Tr::ChatAnswerInTerminal } else { Tr::ChatOpenTerminal };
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

    /// One chip above the composer. Images are big thumbnails that open the viewer (`image_pos` is
    /// the place among the image attachments); other files get an icon and a name. A round x badge
    /// stays visible above the preview and removes the attachment.
    fn render_attachment(
        &self,
        ix: usize,
        path: &PathBuf,
        image_pos: Option<usize>,
        images: &[ChatImage],
        lang: Language,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme().clone();
        let palette = crate::theme::palette(settings::get(cx).theme);
        let badge = div()
            .id(SharedString::from(format!("chat-attachment-x-{}-{ix}", self.term)))
            .absolute()
            .top(px(4.))
            .right(px(4.))
            .size(px(18.))
            .rounded_full()
            .bg(rgba(0x000000b3))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .occlude()
            .tooltip({
                let tip = tr(lang, Tr::ChatRemoveAttachment);
                move |window, cx| Tooltip::new(tip).build(window, cx)
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.remove_attachment(ix, window, cx);
            }))
            .child(Icon::new(Ic::Close).size(px(10.)).text_color(rgb(0xffffff)));
        let body = match image_pos {
            Some(pos) => {
                let images = images.to_vec();
                div()
                    .id(("chat-attachment-img", ix))
                    .w(px(attachment_chip_width(file_dims(path))))
                    .h(px(ATTACHMENT_H))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgb(palette.border))
                    .overflow_hidden()
                    .bg(rgb(palette.bg))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.open_viewer(images.clone(), pos, window, cx)
                    }))
                    .child(img(path.clone()).size_full().object_fit(ObjectFit::Cover))
                    .into_any_element()
            }
            None => h_flex()
                .h(px(48.))
                .max_w(px(200.))
                .px_2()
                .gap_1p5()
                .items_center()
                .rounded(px(8.))
                .border_1()
                .border_color(rgb(palette.border))
                .bg(rgb(palette.bg))
                .child(Icon::new(Ic::File).size(px(14.)).text_color(theme.muted_foreground))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(theme.foreground)
                        .child(attachment_name(path)),
                )
                .into_any_element(),
        };
        div().id(("chat-attachment", ix)).relative().child(body).child(badge).into_any_element()
    }

    /// The suggestion list above the composer.
    fn render_slash_popup(&self, items: &[SlashCommand], lang: Language, cx: &mut Context<Self>) -> Option<AnyElement> {
        if items.is_empty() {
            return None;
        }
        let palette = crate::theme::palette(settings::get(cx).theme);
        let (fg, muted) = (cx.theme().foreground, rgb(palette.muted));
        let text = self.input.read(cx).value().to_string();
        let token = slash::typed_token(&text).unwrap_or_default().to_owned();
        let sel = self.slash_sel.min(items.len() - 1);
        let pill = |label: &'static str| {
            div()
                .flex_shrink_0()
                .px(px(6.))
                .rounded(px(4.))
                .bg(rgb(palette.hover))
                .text_size(px(10.5))
                .text_color(muted)
                .child(label)
        };
        let rows: Vec<AnyElement> = items
            .iter()
            .enumerate()
            .map(|(i, cmd)| {
                let (pre, mid, post) = match slash::match_span(&cmd.name, &token) {
                    Some(r) => (&cmd.name[..r.start], &cmd.name[r.clone()], &cmd.name[r.end..]),
                    None => (cmd.name.as_str(), "", ""),
                };
                let tag = match cmd.source {
                    slash::Source::Builtin => None,
                    s if s.is_skill() => Some(tr(lang, Tr::ChatSlashSkill)),
                    _ => Some(tr(lang, Tr::ChatSlashCommand)),
                };
                let terminal = cmd.opens_dialog(false).then(|| tr(lang, Tr::ChatSlashTerminalBadge));
                let action = slash::complete_action(cmd);
                h_flex()
                    .id(("chat-slash-row", i))
                    .w_full()
                    .px_2()
                    .py(px(4.))
                    .gap_2()
                    .items_center()
                    .cursor_pointer()
                    .when(i == sel, |row| row.bg(rgb(palette.hover)))
                    .hover(|style| style.bg(rgb(palette.hover)))
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .font_family(crate::fonts::UI_MONO)
                            .text_size(px(12.))
                            .text_color(fg)
                            .child(format!("/{pre}"))
                            .child(div().font_weight(FontWeight::BOLD).child(mid.to_owned()))
                            .child(post.to_owned()),
                    )
                    .children(cmd.args_hint.clone().map(|hint| {
                        div()
                            .flex_shrink_0()
                            .font_family(crate::fonts::UI_MONO)
                            .text_size(px(11.5))
                            .text_color(muted)
                            .child(hint)
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(muted)
                            .child(cmd.description.clone()),
                    )
                    .children(tag.map(pill))
                    .children(terminal.map(pill))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.slash_apply(action.clone(), window, cx);
                        this.focus_composer(window, cx);
                    }))
                    .into_any_element()
            })
            .collect();
        Some(
            v_flex()
                .w_full()
                .max_w(px(COLUMN_W))
                .py_1()
                .rounded(px(10.))
                .border_1()
                .border_color(rgb(palette.border))
                .bg(rgb(palette.panel))
                .shadow_md()
                .child(
                    v_flex()
                        .id(("chat-slash-list", self.term))
                        .w_full()
                        .max_h(px(SLASH_POPUP_H))
                        .overflow_y_scroll()
                        .track_scroll(&self.slash_scroll)
                        .children(rows),
                )
                .into_any_element(),
        )
    }

    /// The short note above the composer, until it expires.
    fn render_note(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (text, _) = self.note.as_ref().filter(|(_, at)| at.elapsed() < HINT_TTL)?;
        let palette = crate::theme::palette(settings::get(cx).theme);
        Some(
            div()
                .w_full()
                .max_w(px(COLUMN_W))
                .px_2()
                .text_size(px(11.5))
                .text_color(rgb(palette.muted))
                .child(text.clone())
                .into_any_element(),
        )
    }

    fn render_composer(&mut self, working: bool, lang: Language, cx: &mut Context<Self>) -> AnyElement {
        let palette = crate::theme::palette(settings::get(cx).theme);
        let term = self.term;
        let text = self.input.read(cx).value();
        self.sync_attachments(&text);
        let can_send = should_send(&text, !self.attachments.is_empty());
        let popup_open = !self.slash_items(cx).is_empty();
        let chips = (!self.attachments.is_empty()).then(|| {
            // The viewer walks through the image attachments only.
            let images: Vec<ChatImage> =
                self.attachments.iter().filter(|a| is_image_path(&a.path)).map(|a| ChatImage::Path(a.path.clone())).collect();
            let mut next_image = 0;
            let chips: Vec<AnyElement> = self
                .attachments
                .iter()
                .enumerate()
                .map(|(i, a)| {
                    let p = &a.path;
                    let pos = is_image_path(p).then(|| {
                        next_image += 1;
                        next_image - 1
                    });
                    self.render_attachment(i, p, pos, &images, lang, cx)
                })
                .collect();
            h_flex().w_full().flex_wrap().gap_2().children(chips)
        });
        let weak = cx.weak_entity();
        let input = Textarea::new(&self.input).appearance(false).bordered(false).on_paste(
            move |item, window, cx: &mut App| {
                // A clipboard image becomes an attachment; text falls through to the normal paste.
                let Some(image) = paste_image::clipboard_image(item).cloned() else { return false };
                let weak = weak.clone();
                window.defer(cx, move |window, cx| {
                    let _ = weak.update(cx, |this, cx| this.attach_clipboard_image(image, window, cx));
                });
                true
            },
        );
        // Buttons sit in slots as tall as one input line, so they line up with the text of a
        // one-line prompt and stay on the last line when the prompt grows.
        let slot = |el: Button| h_flex().h(px(COMPOSER_LINE_H)).flex_shrink_0().items_center().child(el);
        v_flex()
            .w_full()
            .max_w(px(COLUMN_W))
            .gap_2()
            .p_2()
            .rounded(px(10.))
            .border_1()
            .border_color(rgb(palette.border))
            .bg(rgb(palette.panel))
            .children(chips)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .items_end()
                    .child(slot(
                        Button::new(("chat-attach", term))
                            .ghost()
                            .small()
                            .icon(Icon::new(Ic::Paperclip).size(px(16.)))
                            .tooltip(tr(lang, Tr::ChatAttach))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.pick_files(window, cx))),
                    ))
                    .child(
                        div()
                            .id(("chat-composer-input", term))
                            .flex_1()
                            .min_w_0()
                            // While suggestions are open they own these keys (the capture phase
                            // runs before the textarea's own bindings); otherwise nothing is touched.
                            .when(popup_open, |el| {
                                el.capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                                    this.slash_move(false, cx);
                                    cx.stop_propagation();
                                }))
                                .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                                    this.slash_move(true, cx);
                                    cx.stop_propagation();
                                }))
                                .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                                    this.slash_tab(window, cx);
                                    cx.stop_propagation();
                                }))
                                .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                                    this.slash_dismiss(cx);
                                    cx.stop_propagation();
                                }))
                                .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                                    if !action.shift && !action.secondary {
                                        this.slash_enter(window, cx);
                                        cx.stop_propagation();
                                    }
                                }))
                            })
                            .child(input),
                    )
                    .child(slot(match composer_button(working, can_send) {
                        ComposerButton::Stop => Button::new(("chat-stop", term))
                            .primary()
                            .small()
                            .icon(Icon::default().path(crate::assets::STOP_ICON).size(px(14.)))
                            .tooltip(tr(lang, Tr::ChatStop))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, _| this.interrupt())),
                        ComposerButton::Send => Button::new(("chat-send", term))
                            .primary()
                            .small()
                            .icon(Icon::new(Ic::ArrowUp).size(px(16.)))
                            .tooltip(tr(lang, Tr::ChatSend))
                            .disabled(!can_send)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.send(window, cx))),
                    })),
            )
            .into_any_element()
    }
}

impl Render for ChatPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let expand_all = settings::get(cx).chat_expand_all;
        if expand_all != self.expand_all {
            // The default state of every row flipped: forget the toggles and measure all rows again.
            self.expand_all = expand_all;
            self.expanded.clear();
            self.show_all.clear();
            self.list.remeasure_items(0..self.list.item_count());
        }
        let lang = settings::language(cx);
        pending::expire(&mut self.pending, pending::now_ms());
        self.drop_stale_ask(window, cx);
        let theme = cx.theme().clone();
        let badge = self.agent.as_ref().and_then(badge_for);
        let kind = badge.as_ref().map(|b| b.kind);
        let detail = badge.and_then(|b| b.detail);
        let working = kind == Some(BadgeKind::Working);
        let waiting = kind == Some(BadgeKind::Waiting);
        let toolbar = self.render_toolbar(lang, cx);
        let body = self.render_body(lang, cx);
        let queued_msgs = self.render_pending(lang, cx);
        let live = working.then(|| self.render_live_strip(detail.clone(), cx));
        let snap = self.snapshot.clone();
        let tool = snap.as_ref().and_then(|s| s.transcript.last_pending_tool()).map(|t| (t.name.as_str(), t.summary.as_str()));
        let questions = snap.as_ref().and_then(|s| {
            let t = s.transcript.last_pending_tool()?;
            match &t.detail {
                ToolDetail::Question(qs) => Some((t.key.clone(), qs.clone())),
                _ => None,
            }
        });
        self.sync_question_card(questions.as_ref().map(|(key, qs)| (key.as_str(), qs.as_slice())));
        let card = waiting.then(|| match &questions {
            Some((_, qs)) => self.render_question_card(qs, lang, cx),
            None => self.render_permission_card(tool, detail, lang, cx),
        });
        let slash_items = self.slash_items(cx);
        let popup = self.render_slash_popup(&slash_items, lang, cx);
        let note = self.render_note(cx);
        let composer = self.render_composer(working, lang, cx);
        let viewer = self.render_viewer(lang, window, cx);
        v_flex()
            .id(("chat-pane", self.term))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.add_files(paths.paths().to_vec(), window, cx);
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(Self::on_pane_key_down))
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
                    .children(queued_msgs)
                    .children(live)
                    .children(card)
                    .children(note)
                    .children(popup)
                    .child(composer),
            )
            .children(viewer)
            .children(self.link_menu.as_ref().map(|menu| menu.overlay(window)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_only_replaces_send_while_working_without_a_message() {
        use ComposerButton::*;
        assert_eq!(composer_button(false, false), Send);
        assert_eq!(composer_button(false, true), Send);
        assert_eq!(composer_button(true, false), Stop);
        assert_eq!(composer_button(true, true), Send);
        assert_eq!(composer_button(true, should_send("   ", false)), Stop);
        assert_eq!(composer_button(true, should_send("", true)), Send);
    }
}
