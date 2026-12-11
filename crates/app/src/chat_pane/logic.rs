//! Pure decisions of the chat view: when it is available, which mode a pane shows, and which
//! bytes the chat buttons send to the terminal.

use sich_proto::{AgentKind, AgentStatus};

/// What a terminal pane shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaneMode {
    #[default]
    Terminal,
    Chat,
}

impl PaneMode {
    pub fn toggled(self) -> Self {
        match self {
            Self::Terminal => Self::Chat,
            Self::Chat => Self::Terminal,
        }
    }
}

/// Chat is offered only for a live Claude Code terminal.
pub fn chat_available(agent: Option<&AgentStatus>, exited: bool) -> bool {
    !exited && agent.is_some_and(|a| a.kind == AgentKind::Claude)
}

/// The mode a pane really shows: the stored choice, else the `chat_default` setting; always
/// the terminal when chat is unavailable.
pub fn effective_mode(stored: Option<PaneMode>, available: bool, chat_default: bool) -> PaneMode {
    if !available {
        return PaneMode::Terminal;
    }
    stored.unwrap_or(if chat_default { PaneMode::Chat } else { PaneMode::Terminal })
}

/// The answer to a permission prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionChoice {
    Allow,
    Deny,
}

/// Keys Claude Code's permission prompt understands: option 1 is "Yes", Esc cancels.
pub fn permission_keys(choice: PermissionChoice) -> &'static [u8] {
    match choice {
        PermissionChoice::Allow => b"1",
        PermissionChoice::Deny => b"\x1b",
    }
}

/// Esc interrupts a running Claude turn.
pub fn interrupt_bytes() -> &'static [u8] {
    b"\x1b"
}

/// Empty or whitespace-only text is never sent.
pub fn should_send(text: &str) -> bool {
    !text.trim().is_empty()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposerAction {
    Send,
    Newline,
}

/// Enter sends, Shift+Enter inserts a newline.
pub fn composer_action(enter: bool, shift: bool) -> Option<ComposerAction> {
    match (enter, shift) {
        (true, false) => Some(ComposerAction::Send),
        (true, true) => Some(ComposerAction::Newline),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sich_proto::AgentState;

    fn status(kind: AgentKind) -> AgentStatus {
        AgentStatus {
            kind,
            state: AgentState::Idle,
            unread: false,
            since_unix_ms: 1,
            detail: None,
            model: None,
            title: None,
            prompt: None,
            message: None,
            subagents: Vec::new(),
            session_id: None,
        }
    }

    #[test]
    fn chat_only_for_live_claude() {
        assert!(chat_available(Some(&status(AgentKind::Claude)), false));
        assert!(!chat_available(Some(&status(AgentKind::Claude)), true));
        assert!(!chat_available(Some(&status(AgentKind::Codex)), false));
        assert!(!chat_available(Some(&status(AgentKind::Gemini)), false));
        assert!(!chat_available(Some(&status(AgentKind::Other)), false));
        assert!(!chat_available(None, false));
    }

    #[test]
    fn effective_mode_respects_availability_stored_and_default() {
        use PaneMode::*;
        // Unavailable: always the terminal, whatever was stored.
        assert_eq!(effective_mode(Some(Chat), false, true), Terminal);
        assert_eq!(effective_mode(None, false, true), Terminal);
        // Stored choice wins over the default.
        assert_eq!(effective_mode(Some(Terminal), true, true), Terminal);
        assert_eq!(effective_mode(Some(Chat), true, false), Chat);
        // No stored choice: the setting decides.
        assert_eq!(effective_mode(None, true, true), Chat);
        assert_eq!(effective_mode(None, true, false), Terminal);
    }

    #[test]
    fn toggled_flips() {
        assert_eq!(PaneMode::Terminal.toggled(), PaneMode::Chat);
        assert_eq!(PaneMode::Chat.toggled(), PaneMode::Terminal);
        assert_eq!(PaneMode::default(), PaneMode::Terminal);
    }

    #[test]
    fn permission_and_interrupt_bytes() {
        assert_eq!(permission_keys(PermissionChoice::Allow), b"1");
        assert_eq!(permission_keys(PermissionChoice::Deny), b"\x1b");
        assert_eq!(interrupt_bytes(), b"\x1b");
    }

    #[test]
    fn blank_text_is_not_sent() {
        assert!(should_send("hi"));
        assert!(should_send("  hi \n"));
        assert!(!should_send(""));
        assert!(!should_send(" \n\t "));
    }

    #[test]
    fn enter_sends_and_shift_enter_adds_a_line() {
        assert_eq!(composer_action(true, false), Some(ComposerAction::Send));
        assert_eq!(composer_action(true, true), Some(ComposerAction::Newline));
        assert_eq!(composer_action(false, false), None);
        assert_eq!(composer_action(false, true), None);
    }
}
