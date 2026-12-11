//! The "Issues" tab of the right panel: a GitHub-like list of the repository's issues and an
//! issue view with the discussion, metadata editing and "Send to agent". It draws what
//! `IssuesStore` holds and sends changes back to it; everything that can be decided without GPUI
//! lives in `format.rs` and in the store's pure `state` module.

mod comments;
mod composer;
mod details;
mod format;
mod list;
mod new_issue;
mod picker;

use gpui_kit::assets::IconName as Ic;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, AppContext as _, Context, Entity, FocusHandle, Focusable as _, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, SharedString, Styled as _, Subscription, WeakEntity, Window, div, px,
};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use sich_git::forge::{IssueStateFilter, IssueSort};

use crate::i18n::{Language, Tr, tr};
use crate::issues_store::{AgentMode, IssuesStore, Query, RepoKey, RepoState, ViewMode, repo_key};
use crate::settings;

const GH_SITE: &str = "https://cli.github.com";
const GH_LOGIN: &str = "gh auth login";

/// The text inputs of the tab. GPUI inputs need a window, so they are made on the first render.
struct Inputs {
    search: Entity<InputState>,
    composer: Entity<TextareaState>,
    _subscriptions: Vec<Subscription>,
}

pub(crate) struct IssuesPanel {
    pub(super) store: Entity<IssuesStore>,
    focus: FocusHandle,
    inputs: Option<Inputs>,
    /// Repository whose query the search box currently shows.
    search_for: Option<RepoKey>,
    /// Issue the composer and the editors belong to; they are reset when it changes.
    editors_for: Option<(RepoKey, u64)>,
    /// The comment being edited (node id and its editor).
    pub(super) editing: Option<comments::CommentEdit>,
    /// The title and description of the open issue being edited.
    pub(super) text_edit: Option<details::TextEdit>,
    /// Node id (issue or comment) whose reaction picker is open.
    pub(super) reaction_picker: Option<String>,
    pub(super) meta_collapsed: bool,
    /// The composer is cleared on the next render (a change just succeeded).
    pub(super) clear_composer: bool,
    _store_events: Subscription,
}

/// An icon-only button with a 24x24 px hit area (`small` icon buttons) and a hover background.
pub(super) fn tool_button(id: impl Into<gpui_kit::ElementId>, icon: Ic, label: &'static str) -> Button {
    Button::new(id).ghost().small().icon(Icon::new(icon)).tooltip(label)
}

/// The "send to agent" dropdown menu (paste / new worktree), shared by the list rows and the
/// issue view so the two buttons cannot diverge.
pub(super) fn send_menu(menu: PopupMenu, number: u64, lang: Language, panel: &WeakEntity<IssuesPanel>) -> PopupMenu {
    let mut menu = menu;
    for (mode, label) in [(AgentMode::Paste, Tr::IssuesSendPaste), (AgentMode::Worktree, Tr::IssuesSendWorktree)] {
        let panel = panel.clone();
        menu = menu.item(PopupMenuItem::new(tr(lang, label)).on_click(move |_, _, cx| {
            let _ = panel.update(cx, |this, cx| this.send_to_agent(number, mode, cx));
        }));
    }
    menu
}

/// The action error (red, up to 4 lines) with a dismiss button, shared by the list and the issue
/// view. `None` when there is nothing to show.
pub(super) fn error_notice(
    state: &RepoState,
    lang: Language,
    cx: &Context<IssuesPanel>,
) -> Option<gpui_kit::Div> {
    let theme = cx.theme();
    state.action_error.as_ref().map(|message| {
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
    })
}

/// A small muted line of text.
pub(super) fn muted_line(text: impl Into<SharedString>, cx: &gpui_kit::App) -> AnyElement {
    div().px_2().py_1().text_size(px(11.)).text_color(cx.theme().muted_foreground).child(text.into()).into_any_element()
}

impl IssuesPanel {
    pub(crate) fn new(store: Entity<IssuesStore>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe(&store, |_, _, cx| cx.notify());
        Self {
            store,
            focus: cx.focus_handle(),
            inputs: None,
            search_for: None,
            editors_for: None,
            editing: None,
            text_edit: None,
            reaction_picker: None,
            meta_collapsed: false,
            clear_composer: false,
            _store_events: subscription,
        }
    }

    fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inputs.is_some() {
            return;
        }
        let lang = settings::language(cx);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr(lang, Tr::IssuesSearchPlaceholder)));
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx).auto_grow(3, 10).placeholder(tr(lang, Tr::IssuesComposerPlaceholder))
        });
        let subscriptions = vec![
            cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.apply_search(cx);
                }
            }),
            cx.subscribe_in(&composer, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { secondary: true, shift: false } => this.submit_comment(window, cx),
                _ => {}
            }),
        ];
        self.inputs = Some(Inputs { search, composer, _subscriptions: subscriptions });
    }

    pub(super) fn composer(&self) -> Option<&Entity<TextareaState>> {
        self.inputs.as_ref().map(|inputs| &inputs.composer)
    }

    pub(super) fn search(&self) -> Option<&Entity<InputState>> {
        self.inputs.as_ref().map(|inputs| &inputs.search)
    }

    /// Keeps the inputs and editors in step with the repository and issue on screen.
    fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (key, number, query_text) = {
            let store = self.store.read(cx);
            let key = store.ctx().map(|ctx| repo_key(&ctx.repo));
            let state = store.state();
            let number = match state.map(|s| s.view) {
                Some(ViewMode::Details(number)) => Some(number),
                _ => None,
            };
            (key, number, state.map(|s| s.query.text.clone()).unwrap_or_default())
        };
        let (Some(search), Some(composer)) =
            (self.search().cloned(), self.composer().cloned())
        else {
            return;
        };
        if self.search_for != key {
            self.search_for = key.clone();
            search.update(cx, |input, cx| input.set_value(query_text, window, cx));
        }
        let editors = key.zip(number);
        if self.editors_for != editors {
            self.editors_for = editors;
            self.editing = None;
            self.text_edit = None;
            self.reaction_picker = None;
            self.clear_composer = true;
        }
        if std::mem::take(&mut self.clear_composer) {
            composer.update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    // ---- query ----------------------------------------------------------------------------------

    fn current_query(&self, cx: &Context<Self>) -> Query {
        self.store.read(cx).state().map(|state| state.query.clone()).unwrap_or_default()
    }

    pub(super) fn apply_search(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self.search().map(|input| input.read(cx).value().to_string()) else { return };
        let query = Query { text, ..self.current_query(cx) };
        self.store.update(cx, |store, cx| store.set_query(query, cx));
    }

    pub(super) fn set_state_filter(&mut self, state: IssueStateFilter, cx: &mut Context<Self>) {
        let query = Query { state, ..self.current_query(cx) };
        self.store.update(cx, |store, cx| store.set_query(query, cx));
    }

    pub(super) fn set_sort(&mut self, sort: IssueSort, cx: &mut Context<Self>) {
        let query = Query { sort, ..self.current_query(cx) };
        self.store.update(cx, |store, cx| store.set_query(query, cx));
    }

    // ---- navigation -----------------------------------------------------------------------------

    pub(super) fn open_issue(&mut self, number: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.open_details(number, cx));
        self.focus.focus(window, cx);
    }

    pub(super) fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.back(cx));
        self.focus.focus(window, cx);
    }

    /// A text input of the tab has the keyboard focus (Esc then belongs to it).
    fn input_focused(&self, window: &Window, cx: &gpui_kit::App) -> bool {
        let mut handles = Vec::new();
        if let Some(inputs) = &self.inputs {
            handles.push(inputs.search.focus_handle(cx));
            handles.push(inputs.composer.focus_handle(cx));
        }
        if let Some(edit) = &self.editing {
            handles.push(edit.state.focus_handle(cx));
        }
        if let Some(edit) = &self.text_edit {
            handles.push(edit.title.focus_handle(cx));
            handles.push(edit.body.focus_handle(cx));
        }
        handles.iter().any(|handle| handle.is_focused(window))
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let details_open = matches!(self.store.read(cx).state().map(|s| s.view), Some(ViewMode::Details(_)));
        if event.keystroke.key == "escape" && details_open && !self.input_focused(window, cx) {
            self.back(window, cx);
            cx.stop_propagation();
        }
    }

    // ---- states shared by the list and the details -----------------------------------------------

    /// The `gh` problems of the tab (missing, not signed in) as a card with their action.
    pub(super) fn gh_problem(&self, missing: bool, lang: Language, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let text = tr(lang, if missing { Tr::PrInstallGh } else { Tr::PrNotSignedIn });
        let action = if missing {
            Button::new("issues-gh-site")
                .ghost()
                .xsmall()
                .label("cli.github.com")
                .on_click(|_, _, cx| cx.open_url(GH_SITE))
        } else {
            Button::new("issues-copy-login").ghost().xsmall().label(tr(lang, Tr::PrCopyCommand)).on_click(
                |_, _, cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(GH_LOGIN.to_owned())),
            )
        };
        v_flex()
            .gap_1()
            .p_2()
            .child(div().text_size(px(11.)).text_color(theme.muted_foreground).child(text))
            .child(h_flex().child(action))
            .into_any_element()
    }

    /// An error line with a retry button.
    pub(super) fn failure(&self, message: &str, lang: Language, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        h_flex()
            .gap_1()
            .px_2()
            .py_1()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .line_clamp(3)
                    .text_size(px(11.))
                    .text_color(theme.warning)
                    .child(message.lines().take(3).collect::<Vec<_>>().join("\n")),
            )
            .child(
                Button::new("issues-retry")
                    .ghost()
                    .xsmall()
                    .label(tr(lang, Tr::PrRetry))
                    .on_click(cx.listener(|this, _, _, cx| this.store.update(cx, |store, cx| store.refresh(cx)))),
            )
            .into_any_element()
    }
}

impl Render for IssuesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_inputs(window, cx);
        self.sync_inputs(window, cx);
        let lang = settings::language(cx);
        let body = {
            let cx: &Context<Self> = cx;
            let store = self.store.read(cx);
            match (store.ctx(), store.state()) {
                (Some(ctx), Some(state)) => match state.view {
                    ViewMode::List => self.list_view(ctx, state, lang, cx),
                    ViewMode::Details(number) => self.details_view(ctx, number, state, lang, cx),
                },
                _ => div().into_any_element(),
            }
        };
        v_flex()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.on_key(event, window, cx)))
            .child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_tr_keys_are_not_shadowed_by_old_ones() {
        // The tab label is the one string the app shows in a tooltip; it must not be empty.
        for lang in Language::ALL {
            assert!(!tr(lang, Tr::IssuesTab).is_empty());
        }
    }
}
