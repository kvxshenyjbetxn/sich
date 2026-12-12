//! Clipboard features of the chat: the row copy buttons and the "ask about selection" pill. The
//! text selection itself is gpui-component's window-level `TextSelection`; the decisions (what
//! is copied, the quote format, the pill position) live in `clip.rs`.

use gpui_kit::assets::IconName as Ic;
use gpui_kit::base::TextSelection;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, h_flex};
use gpui_kit::{
    AnyElement, ClipboardItem, Context, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseUpEvent, ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div,
    px, rgb,
};
use std::time::Duration;

use crate::i18n::{Language, Tr, tr};
use crate::theme::Palette;

use super::ChatPane;
use super::clip::{self, COPIED_FLASH_MS, PILL_H};

/// The floating "ask about selection" button: its text and its position inside the message list.
pub struct AskPill {
    /// The selected text, taken when the mouse went up.
    pub text: String,
    pub x: f32,
    pub y: f32,
}

impl ChatPane {
    /// The hover copy button of row `ix` (checked against its key, the list may have changed).
    pub(super) fn copy_row(&mut self, ix: usize, key: &str, cx: &mut Context<Self>) {
        let text = self
            .snapshot
            .as_ref()
            .and_then(|s| s.transcript.items.get(ix))
            .filter(|item| item.key() == key)
            .and_then(clip::copy_text);
        let Some(text) = text else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = Some(key.to_string());
        self.copied_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(COPIED_FLASH_MS)).await;
            let _ = this.update(cx, |pane, cx| {
                pane.copied = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The copy button of a code block in assistant message `row_key`.
    pub(super) fn copy_code(&mut self, row_key: &str, code: String, cx: &mut Context<Self>) {
        let id = super::rows::code_copy_id(row_key, &code);
        cx.write_to_clipboard(ClipboardItem::new_string(code));
        self.copied_code = Some(id);
        self.copied_code_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(COPIED_FLASH_MS)).await;
            let _ = this.update(cx, |pane, cx| {
                pane.copied_code = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn hide_ask(&mut self, cx: &mut Context<Self>) {
        if self.ask.take().is_some() {
            cx.notify();
        }
    }

    /// Left button went down in the message list: a selection may start; any open pill goes away.
    pub(super) fn on_body_mouse_down(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.press_in_body = Some((f32::from(event.position.x), f32::from(event.position.y)));
        self.hide_ask(cx);
    }

    /// Left button went up in the message list: when a selection that started in it is left, show
    /// the pill above the point.
    pub(super) fn on_body_mouse_up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(down) = self.press_in_body.take() else { return };
        if !TextSelection::has_selection(window, cx) {
            return self.hide_ask(cx);
        }
        let text = TextSelection::selected_text(window, cx);
        if text.trim().is_empty() {
            return self.hide_ask(cx);
        }
        let area = self.body_bounds.get();
        let label = tr(crate::settings::language(cx), Tr::ChatAsk);
        let (x, y) = clip::pill_position(
            clip::pill_anchor(down, (f32::from(event.position.x), f32::from(event.position.y))),
            (f32::from(area.origin.x), f32::from(area.origin.y), f32::from(area.size.width), f32::from(area.size.height)),
            (clip::pill_width(label), PILL_H),
        );
        self.ask = Some(AskPill { text, x, y });
        cx.notify();
    }

    /// The pill was pressed: quote the selection into the composer (without sending) and focus it.
    fn ask_about_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pill) = self.ask.take() else { return };
        let existing = self.input.read(cx).value().to_string();
        if let Some(next) = clip::quote_for_composer(&existing, &pill.text) {
            let end = next.len();
            self.input.update(cx, |input, cx| {
                input.set_value(next, window, cx);
                input.set_selected_range(end..end, cx);
            });
            TextSelection::clear(window, cx);
            self.focus_composer(window, cx);
        }
        cx.notify();
    }

    /// Escape hides the pill.
    pub(super) fn on_pane_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            self.hide_ask(cx);
        }
    }

    /// Drops a pill whose selection is gone (cleared by a click elsewhere, Ctrl+A, ...).
    pub(super) fn drop_stale_ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ask.is_some() && !TextSelection::has_selection(window, cx) {
            self.ask = None;
        }
    }

    pub(super) fn render_ask_pill(&self, lang: Language, palette: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pill = self.ask.as_ref()?;
        let tip = tr(lang, Tr::ChatAskTooltip);
        Some(
            h_flex()
                .id(("chat-ask", self.term))
                .absolute()
                .left(px(pill.x))
                .top(px(pill.y))
                .h(px(PILL_H))
                .px(px(10.))
                .gap_1p5()
                .items_center()
                .rounded_full()
                .border_1()
                .border_color(rgb(palette.border))
                .bg(rgb(palette.panel))
                .shadow_md()
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(rgb(palette.text))
                .hover(|style| style.bg(rgb(palette.hover)))
                .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx))
                // On press, not on click: the press clears the window selection, and the pill is
                // dropped with it before a click could complete.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.ask_about_selection(window, cx);
                    }),
                )
                .child(Icon::new(Ic::Reply).size(px(12.)))
                .child(div().child(tr(lang, Tr::ChatAsk)))
                .into_any_element(),
        )
    }
}
