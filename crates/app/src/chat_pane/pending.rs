//! Messages sent from the chat that the transcript does not show yet (Claude Code queues them
//! while it works). Pure logic: the pane keeps the list, the transcript resolves entries.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use sich_proto::AgentState;

use crate::chat::{ChatItem, UserMsg};

use super::logic::{attachment_name, strip_paste_markers};

/// A pending message older than this is dropped (it was lost or never reached the agent).
pub const EXPIRY_MS: u64 = 10 * 60 * 1000;

#[derive(Clone, Debug, PartialEq)]
pub struct PendingMsg {
    pub id: u64,
    /// What the user typed (without the attachment paths the composer adds).
    pub text: String,
    pub images: Vec<PathBuf>,
    /// Unix time in ms.
    pub sent_at_ms: u64,
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Trim and collapse all whitespace runs to one space.
pub fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Slash commands do not become user messages in the transcript, so they are never pending.
pub fn should_track(text: &str, has_attachments: bool) -> bool {
    has_attachments || (!text.trim().is_empty() && !text.trim_start().starts_with('/'))
}

/// Whether the transcript user message `item` is the pending message.
pub fn matches(pending: &PendingMsg, item: &UserMsg) -> bool {
    let item_text = normalize(&strip_paste_markers(&item.text));
    let needle = normalize(&strip_paste_markers(&pending.text));
    if !needle.is_empty() && item_text.contains(&needle) {
        return true;
    }
    // Attachment paths sit in the middle of the sent text, so the typed text alone may not appear
    // as one piece; the files then decide.
    if !needle.is_empty() && pending.images.is_empty() {
        return false;
    }
    // Attachments only: the message carries the file paths (or shows them as images).
    !item.images.is_empty()
        || pending.images.iter().any(|p| {
            let name = attachment_name(p);
            !name.is_empty() && item_text.contains(&normalize(&name))
        })
}

/// Removes the pending messages the transcript now shows. A transcript message resolves at most
/// one pending message (oldest first), and only if it is not older than the send. Returns
/// whether anything was removed.
pub fn resolve(pending: &mut Vec<PendingMsg>, items: &[ChatItem]) -> bool {
    if pending.is_empty() {
        return false;
    }
    let users: Vec<&UserMsg> = items
        .iter()
        .filter_map(|item| match item {
            ChatItem::User(m) if m.ts_ms.is_some() => Some(m),
            _ => None,
        })
        .collect();
    let mut used = vec![false; users.len()];
    let before = pending.len();
    pending.retain(|p| {
        let hit = users
            .iter()
            .enumerate()
            .find(|(i, m)| !used[*i] && m.ts_ms.is_some_and(|ts| ts >= p.sent_at_ms) && matches(p, m))
            .map(|(i, _)| i);
        match hit {
            Some(i) => {
                used[i] = true;
                false
            }
            None => true,
        }
    });
    pending.len() != before
}

/// Drops messages older than `EXPIRY_MS`. Returns whether anything was removed.
pub fn expire(pending: &mut Vec<PendingMsg>, now_ms: u64) -> bool {
    let before = pending.len();
    pending.retain(|p| now_ms.saturating_sub(p.sent_at_ms) <= EXPIRY_MS);
    pending.len() != before
}

/// "Queued" (the agent is busy or waiting) versus "Sending" (it should pick the message up now).
pub fn is_queued(agent: Option<AgentState>) -> bool {
    matches!(agent, Some(AgentState::Working | AgentState::Waiting))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pm(id: u64, text: &str, sent: u64) -> PendingMsg {
        PendingMsg { id, text: text.into(), images: vec![], sent_at_ms: sent }
    }

    fn user(text: &str, ts: Option<u64>) -> ChatItem {
        ChatItem::User(UserMsg { key: text.into(), text: text.into(), images: vec![], ts_ms: ts })
    }

    #[test]
    fn normalizes_whitespace() {
        assert_eq!(normalize("  a \n\t b  "), "a b");
        assert_eq!(normalize(""), "");
    }

    #[test]
    fn wrapped_paste_resolves_the_whole_pending_prompt() {
        let mut pending = vec![pm(1, "before\nhello\nafter", 100)];
        let echo = user("before\n<pasted_content id=\"a1\">\nhello\n</pasted_content id=\"a1\">\nafter", Some(101));
        assert!(resolve(&mut pending, &[echo]));
        assert!(pending.is_empty());
    }

    #[test]
    fn matching_message_resolves() {
        let mut p = vec![pm(1, "fix the  bug", 100)];
        assert!(resolve(&mut p, &[user("fix the bug\n", Some(150))]));
        assert!(p.is_empty());
    }

    #[test]
    fn no_match_keeps_pending() {
        let mut p = vec![pm(1, "fix the bug", 100)];
        assert!(!resolve(&mut p, &[user("something else", Some(150))]));
        assert_eq!(p.len(), 1);
    }

    #[test]
    fn older_or_untimed_messages_do_not_resolve() {
        let mut p = vec![pm(1, "hi", 100)];
        assert!(!resolve(&mut p, &[user("hi", Some(50)), user("hi", None)]));
        assert_eq!(p.len(), 1);
    }

    #[test]
    fn attachment_prefix_in_transcript_text_is_ignored() {
        let mut p = vec![pm(1, "look at this", 10)];
        assert!(resolve(&mut p, &[user("C:\\tmp\\a.png \"C:\\My Dir\\b.png\" look at this", Some(20))]));
        assert!(p.is_empty());
    }

    #[test]
    fn attachment_only_matches_by_file_name_or_images() {
        let mut p = vec![PendingMsg { id: 1, text: String::new(), images: vec![PathBuf::from("/x/shot.png")], sent_at_ms: 10 }];
        assert!(!resolve(&mut p, &[user("unrelated", Some(20))]));
        assert!(resolve(&mut p, &[user("/x/shot.png", Some(20))]));
        let mut p = vec![PendingMsg { id: 1, text: String::new(), images: vec![PathBuf::from("/x/shot.png")], sent_at_ms: 10 }];
        let with_image = ChatItem::User(UserMsg {
            key: "k".into(),
            text: String::new(),
            images: vec![crate::chat::ChatImage::Path(PathBuf::from("/x/shot.png"))],
            ts_ms: Some(20),
        });
        assert!(resolve(&mut p, &[with_image]));
    }

    #[test]
    fn duplicates_resolve_one_at_a_time_in_order() {
        let mut p = vec![pm(1, "again", 100), pm(2, "again", 200)];
        assert!(resolve(&mut p, &[user("again", Some(150))]));
        assert_eq!(p.iter().map(|m| m.id).collect::<Vec<_>>(), vec![2]);
        // The same transcript message does not resolve the second one on a later pass...
        assert!(!resolve(&mut p, &[user("again", Some(150))]));
        // ...a new one does.
        assert!(resolve(&mut p, &[user("again", Some(150)), user("again", Some(250))]));
        assert!(p.is_empty());
    }

    #[test]
    fn two_equal_messages_both_present_resolve_together() {
        let mut p = vec![pm(1, "x", 100), pm(2, "x", 110)];
        assert!(resolve(&mut p, &[user("x", Some(120)), user("x", Some(130))]));
        assert!(p.is_empty());
        let mut p = vec![pm(1, "x", 100), pm(2, "x", 110)];
        assert!(resolve(&mut p, &[user("x", Some(120))]));
        assert_eq!(p.len(), 1);
    }

    #[test]
    fn expiry() {
        let mut p = vec![pm(1, "a", 0), pm(2, "b", EXPIRY_MS)];
        assert!(!expire(&mut p, EXPIRY_MS));
        assert!(expire(&mut p, EXPIRY_MS + 1));
        assert_eq!(p.iter().map(|m| m.id).collect::<Vec<_>>(), vec![2]);
        assert!(!expire(&mut p, 0));
    }

    #[test]
    fn tracking_and_queue_label() {
        assert!(should_track("hello", false));
        assert!(should_track("", true));
        assert!(should_track("/tmp/file notes", true));
        assert!(!should_track("/compact", false));
        assert!(!should_track("  ", false));
        assert!(is_queued(Some(AgentState::Working)));
        assert!(is_queued(Some(AgentState::Waiting)));
        assert!(!is_queued(Some(AgentState::Done)));
        assert!(!is_queued(Some(AgentState::Idle)));
        assert!(!is_queued(None));
    }

    #[test]
    fn typed_text_split_by_an_inline_path_still_matches_by_file() {
        let mut p = pm(1, "look at this", 100);
        p.images = vec![PathBuf::from("/tmp/shot.png")];
        let split = UserMsg { key: "k".into(), text: "look /tmp/shot.png at this".into(), images: vec![], ts_ms: Some(200) };
        assert!(matches(&p, &split));
        let other = UserMsg { key: "k".into(), text: "something else".into(), images: vec![], ts_ms: Some(200) };
        assert!(!matches(&p, &other));
        // no attachments: the text must appear as one piece
        assert!(!matches(&pm(1, "look at this", 100), &split));
    }
}
