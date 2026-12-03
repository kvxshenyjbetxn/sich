//! Platform-neutral system notifications. Windows goes through `win_toast` (toast XML, WinRT);
//! elsewhere (macOS) through GPUI's `show_system_notification`. The pure tag helpers and the
//! dispatch are compiled and tested on every platform.

use futures::channel::mpsc::UnboundedSender;
use gpui_kit::{App, SystemNotification};
use sich_proto::TermId;

use crate::tray::UiEvent;

const TAG_PREFIX: &str = "term-";

/// Notification tag for a terminal; replaces that terminal's earlier notification.
pub fn tag_for(id: TermId) -> String {
    format!("{TAG_PREFIX}{id}")
}

/// Inverse of [`tag_for`]; `None` for any other tag (e.g. the test notification).
#[cfg_attr(windows, allow(dead_code))]
pub fn parse_tag(tag: &str) -> Option<TermId> {
    tag.strip_prefix(TAG_PREFIX)?.parse().ok()
}

/// The GPUI notification for an agent (`Some(id)`) or the test notification (`None`).
/// GPUI's `SystemNotification` has no sound field, so the macOS sound is the system default.
#[cfg_attr(windows, allow(dead_code))]
fn build(title: &str, body: &str, id: Option<TermId>) -> SystemNotification {
    SystemNotification {
        tag: id.map_or_else(|| "sich-test".to_owned(), tag_for).into(),
        title: title.to_owned().into(),
        body: body.to_owned().into(),
        actions: Vec::new(),
    }
}

/// Shows a notification; clicking it focuses the terminal `id` (Windows: via `tx`, elsewhere: via
/// the handler from [`install_click_handler`]).
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn show(cx: &App, title: &str, body: &str, silent: bool, id: Option<TermId>, tx: &UnboundedSender<UiEvent>) {
    #[cfg(windows)]
    {
        let xml = crate::notify::toast_xml(title, body, silent);
        crate::win_toast::show(&xml, id, tx.clone());
        let _ = cx;
    }
    #[cfg(not(windows))]
    cx.show_system_notification(build(title, body, id));
}

/// Clears the notification of a terminal that was seen.
pub fn remove(cx: &App, id: TermId) {
    #[cfg(windows)]
    {
        crate::win_toast::remove(id);
        let _ = cx;
    }
    #[cfg(not(windows))]
    cx.dismiss_system_notification(&tag_for(id));
}

/// Registers (once, at startup) the handler turning a notification click into `FocusTerminal`.
#[cfg_attr(windows, allow(unused_variables))]
pub fn install_click_handler(cx: &App, tx: UnboundedSender<UiEvent>) {
    #[cfg(not(windows))]
    cx.on_system_notification_response(move |response, _| {
        if let Some(id) = parse_tag(&response.tag) {
            let _ = tx.unbounded_send(UiEvent::FocusTerminal(id));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_round_trips() {
        for id in [0, 1, 42, u64::MAX] {
            assert_eq!(parse_tag(&tag_for(id)), Some(id));
        }
    }

    #[test]
    fn foreign_tags_are_ignored() {
        for tag in ["", "term-", "term-x", "term--1", "sich-test", "xterm-1", "term-1 "] {
            assert_eq!(parse_tag(tag), None, "{tag:?}");
        }
    }

    #[test]
    fn build_uses_term_tag_or_test_tag() {
        let n = build("t", "b", Some(7));
        assert_eq!((n.tag.as_ref(), n.title.as_ref(), n.body.as_ref()), ("term-7", "t", "b"));
        assert!(n.actions.is_empty());
        let t = build("t", "b", None);
        assert_eq!(parse_tag(&t.tag), None);
    }
}
