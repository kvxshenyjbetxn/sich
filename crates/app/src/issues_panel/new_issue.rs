//! The "New issue" dialog: title, description, labels, assignees and a milestone. Errors stay
//! inline so the typed text is never lost; on success the new issue opens in the tab.

use std::cell::Cell;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::assets::IconName as Ic;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::Cancel;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, ClipboardEntry, ClipboardItem, Context, Entity, ExternalPaths, Focusable as _, Hsla, Image,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px, rgb,
};
use sich_git::forge::{NewIssue, image_content_type};

use super::IssuesPanel;
use super::picker::{self, Candidate, Kind, PickerView};
use crate::i18n::{Tr, tr};
use crate::issues_store::{IssuesCtx, IssuesStore};
use crate::paste_image;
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

/// The kind to show after "+" of `clicked` was pressed while `open` is shown (`None` closes the
/// picker): the open kind toggles off, another kind switches.
fn pick_toggle(open: Option<Kind>, clicked: Kind) -> Option<Kind> {
    if open == Some(clicked) { None } else { Some(clicked) }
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

/// The placeholder text shown while image number `n` of the dialog uploads.
fn placeholder_text(n: usize) -> String {
    format!("![Uploading image-{n}…]()")
}

/// The image files among `paths` (by extension), in order.
fn image_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths.iter().filter(|path| image_content_type(path).is_some()).cloned().collect()
}

/// What to insert for `placeholder` when `before` is the text before the cursor: on its own line.
fn insertion_text(before: &str, placeholder: &str) -> String {
    let lead = if before.is_empty() || before.ends_with('\n') { "" } else { "\n" };
    format!("{lead}{placeholder}\n")
}

/// Byte range of the first `placeholder` in `body`, or `None` when the user deleted it.
fn placeholder_range(body: &str, placeholder: &str) -> Option<Range<usize>> {
    let start = body.find(placeholder)?;
    Some(start..start + placeholder.len())
}

/// Where byte `offset` lands after `range` is replaced by `new_len` bytes: offsets before the
/// range stay, offsets after it shift, offsets inside it move to the end of the replacement.
fn shift_offset(offset: usize, range: &Range<usize>, new_len: usize) -> usize {
    if offset <= range.start {
        offset
    } else if offset >= range.end {
        offset - range.len() + new_len
    } else {
        range.start + new_len
    }
}

/// The image files a paste carries; a clipboard bitmap is saved first. Empty means the paste
/// is not ours and the default text paste applies.
fn pasted_image_files(item: &ClipboardItem) -> Vec<PathBuf> {
    match classify_clipboard(item.entries()) {
        PastedImages::Clipboard(image) => {
            paste_image::save(image, &paste_image::paste_dir().join("issues"), paste_image::now_ms())
                .map(|path| vec![path])
                .unwrap_or_default()
        }
        PastedImages::Files(paths) => paths,
        PastedImages::None => Vec::new(),
    }
}

/// The images carried by a paste.
#[derive(Debug)]
enum PastedImages<'a> {
    /// A clipboard bitmap (no text or files alongside it).
    Clipboard(&'a Image),
    /// Copied image files (non-image files are ignored).
    Files(Vec<PathBuf>),
    /// Nothing to attach: the default text paste applies.
    None,
}

fn classify_clipboard(entries: &[ClipboardEntry]) -> PastedImages<'_> {
    if let Some(image) = paste_image::pick_image(entries) {
        return PastedImages::Clipboard(image);
    }
    let files: Vec<PathBuf> = entries
        .iter()
        .filter_map(|entry| match entry {
            ClipboardEntry::ExternalPaths(paths) => Some(image_paths(paths.paths())),
            _ => None,
        })
        .flatten()
        .collect();
    if files.is_empty() { PastedImages::None } else { PastedImages::Files(files) }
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
    /// A non-blocking note (e.g. an image fell back to its local path).
    notice: Option<String>,
    /// Images being uploaded; submitting waits for them.
    uploading: usize,
    /// Numbers the upload placeholders of this dialog.
    image_counter: usize,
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
            notice: None,
            uploading: 0,
            image_counter: 0,
            _subscriptions: subscriptions,
        }
    }

    /// Hides the inline picker and puts the focus back on the title.
    fn close_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picking.take().is_some() {
            self.title.focus_handle(cx).focus(window, cx);
            cx.notify();
        }
    }

    /// "+" of `kind`: opens its picker, or closes it when it is the one already open.
    fn toggle_pick(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        match pick_toggle(self.picking.as_ref().map(|(open, _)| *open), kind) {
            Some(kind) => self.start_pick(kind, window, cx),
            None => self.close_picker(window, cx),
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
        if self.submitting || self.uploading > 0 {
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

    fn on_drop(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        for path in image_paths(paths) {
            self.attach_image(path, window, cx);
        }
    }

    /// Inserts an upload placeholder at the cursor and swaps it for the image markdown (or the
    /// local path when the upload fails) once the upload finishes.
    fn attach_image(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.image_counter += 1;
        let placeholder = placeholder_text(self.image_counter);
        let text = {
            let state = self.body.read(cx);
            let value = state.value();
            insertion_text(value.get(..state.cursor()).unwrap_or(""), &placeholder)
        };
        self.body.update(cx, |state, cx| state.insert(text, window, cx));
        self.uploading += 1;
        self.notice = None;
        let (sender, receiver) = futures::channel::oneshot::channel::<Result<String, String>>();
        let done: crate::issues_store::Done<String> = Box::new(move |result, _| {
            let _ = sender.send(result);
        });
        let upload_path = path.clone();
        self.store.update(cx, |store, cx| store.upload_image(upload_path, done, cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = receiver.await.unwrap_or_else(|_| Err(String::new()));
            let _ = this.update_in(cx, |this, window, cx| {
                this.uploading = this.uploading.saturating_sub(1);
                let replacement = match result {
                    Ok(url) => format!("![image]({url})"),
                    Err(error) => {
                        let lang = settings::language(cx);
                        this.notice = Some(format!("{}: {error}", tr(lang, Tr::IssuesImageUploadFailed)));
                        paste_image::path_text(&path)
                    }
                };
                // Edit in place (not `set_value`) so the caret, scroll and undo history survive.
                this.body.update(cx, |state, cx| {
                    let Some(range) = placeholder_range(&state.value(), &placeholder) else { return };
                    let (selected, reversed) = (state.selected_range(), state.is_selection_reversed());
                    state.set_selected_range(range.clone(), cx);
                    state.replace(replacement.clone(), window, cx);
                    let shift = |offset| shift_offset(offset, &range, replacement.len());
                    state.set_selected_range_with_direction(shift(selected.start)..shift(selected.end), reversed, cx);
                });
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
                    .small()
                    .icon(Icon::new(Ic::Plus))
                    .tooltip(tr(lang, Tr::DetAdd))
                    .on_click(cx.listener(move |this, _, window, cx| this.toggle_pick(kind, window, cx))),
            )
    }
}

impl Render for NewIssueDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = settings::language(cx);
        let theme = cx.theme().clone();
        let busy = self.submitting || self.uploading > 0;
        let can_submit = !busy && !self.title.read(cx).value().trim().is_empty();
        let _ = Hsla::from(rgb(0));
        let this = cx.weak_entity();
        let picker = self.picking.as_ref().map(|(_, view)| view.clone());
        v_flex()
            .gap_2()
            .child(Input::new(&self.title))
            .child(
                div()
                    .w_full()
                    .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                        this.on_drop(paths.paths(), window, cx)
                    }))
                    .child(Textarea::new(&self.body).on_paste(move |item, window, cx: &mut App| {
                        let paths = pasted_image_files(item);
                        if paths.is_empty() {
                            return false;
                        }
                        let this = this.clone();
                        window.defer(cx, move |window, cx| {
                            let _ = this.update(cx, |this, cx| this.on_drop(&paths, window, cx));
                        });
                        true
                    })),
            )
            .child(self.section(Kind::Label, Tr::IssuesLabels, cx))
            .child(self.section(Kind::Assignee, Tr::IssuesAssignees, cx))
            .child(self.section(Kind::Milestone, Tr::IssuesMilestone, cx))
            .children(picker.map(|view| {
                v_flex()
                    .p_1()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme.border)
                    // Escape closes only the picker, not the whole dialog (the dialog root
                    // handles `Cancel` too, but this handler is closer to the focus and stops it).
                    .on_action(cx.listener(|this, _: &Cancel, window, cx| this.close_picker(window, cx)))
                    .child(h_flex().justify_end().child(
                        Button::new("issue-new-picker-close")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(Ic::Close))
                            .tooltip(tr(lang, Tr::Close))
                            .on_click(cx.listener(|this, _, window, cx| this.close_picker(window, cx))),
                    ))
                    .child(view)
            }))
            .children(self.error.as_ref().map(|error| {
                div().text_size(px(11.)).text_color(theme.red).line_clamp(4).child(error.clone())
            }))
            .children((self.uploading > 0).then(|| {
                div().text_size(px(11.)).text_color(theme.muted_foreground).child(tr(lang, Tr::IssuesImageUploading))
            }))
            .children(self.notice.as_ref().map(|notice| {
                div().text_size(px(11.)).text_color(theme.muted_foreground).line_clamp(4).child(notice.clone())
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
                            .loading(busy)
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
    fn plus_toggles_the_open_picker_and_switches_kinds() {
        for kind in [Kind::Label, Kind::Assignee, Kind::Milestone] {
            assert_eq!(pick_toggle(None, kind), Some(kind), "opens");
            assert_eq!(pick_toggle(Some(kind), kind), None, "same kind closes");
            for other in [Kind::Label, Kind::Assignee, Kind::Milestone] {
                if other != kind {
                    assert_eq!(pick_toggle(Some(other), kind), Some(kind), "other kind switches");
                }
            }
        }
    }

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

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    fn png() -> Image {
        Image { format: gpui_kit::ImageFormat::Png, bytes: vec![1], id: 1 }
    }

    fn files(names: &[&str]) -> ClipboardEntry {
        ClipboardEntry::ExternalPaths(ExternalPaths(paths(names).into_iter().collect()))
    }

    #[test]
    fn placeholder_is_numbered() {
        assert_eq!(placeholder_text(3), "![Uploading image-3…]()");
        assert_ne!(placeholder_text(1), placeholder_text(2));
    }

    #[test]
    fn only_image_files_are_kept() {
        let all = paths(&["a.png", "b.TXT", "c.JPG", "d", "e.svg", "f.webp"]);
        assert_eq!(image_paths(&all), paths(&["a.png", "c.JPG", "f.webp"]));
        assert!(image_paths(&paths(&["x.pdf"])).is_empty());
        assert!(image_paths(&[]).is_empty());
    }

    #[test]
    fn insertion_goes_on_its_own_line() {
        assert_eq!(insertion_text("", "P"), "P\n");
        assert_eq!(insertion_text("text\n", "P"), "P\n");
        assert_eq!(insertion_text("text", "P"), "\nP\n");
    }

    #[test]
    fn placeholder_range_finds_the_first_one_only_if_present() {
        let ph = placeholder_text(1);
        let body = format!("a\n{ph}\nb {ph}");
        assert_eq!(placeholder_range(&body, &ph), Some(2..2 + ph.len()));
        assert_eq!(placeholder_range("deleted", &ph), None);
        assert_eq!(placeholder_range("", &ph), None);
        assert_eq!(placeholder_range("é𝄞P", "P"), Some(6..7), "byte offsets past multibyte chars");
    }

    #[test]
    fn caret_shifts_with_the_replacement() {
        let range = 10..20;
        assert_eq!(shift_offset(3, &range, 4), 3, "before stays");
        assert_eq!(shift_offset(10, &range, 4), 10, "at the start stays");
        assert_eq!(shift_offset(20, &range, 4), 14, "at the end shifts");
        assert_eq!(shift_offset(25, &range, 30), 45, "after shifts by the length change");
        assert_eq!(shift_offset(15, &range, 4), 14, "inside moves to the replacement's end");
    }

    #[test]
    fn clipboard_classification() {
        let bitmap = [ClipboardEntry::Image(png())];
        assert!(matches!(classify_clipboard(&bitmap), PastedImages::Clipboard(_)));
        let text = [ClipboardEntry::String(gpui_kit::ClipboardString::new("hi".into()))];
        assert!(matches!(classify_clipboard(&text), PastedImages::None));
        assert!(matches!(classify_clipboard(&[]), PastedImages::None));
        match classify_clipboard(&[files(&["a.png", "b.txt"])]) {
            PastedImages::Files(found) => assert_eq!(found, paths(&["a.png"])),
            other => panic!("{other:?}"),
        }
        assert!(matches!(classify_clipboard(&[files(&["b.txt"])]), PastedImages::None));
        // A file copy that also carries a preview bitmap pastes the files, not the bitmap.
        let mixed = [ClipboardEntry::Image(png()), files(&["a.gif"])];
        assert!(matches!(classify_clipboard(&mixed), PastedImages::Files(_)));
    }
}
