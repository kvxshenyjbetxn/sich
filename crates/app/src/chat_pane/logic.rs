//! Pure decisions of the chat view: when it is available, which mode a pane shows, and which
//! bytes the chat buttons send to the terminal.

use sich_proto::{AgentKind, AgentStatus};

use crate::chat::Question;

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

/// How a question card can be answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionMode {
    /// One digit key selects and submits an option.
    Buttons,
    /// Multi-question, multi-select or too many options: answer in the terminal.
    TerminalOnly,
}

pub fn question_mode(questions: &[Question]) -> QuestionMode {
    match questions {
        [q] if !q.multi_select && q.options.len() <= 9 => QuestionMode::Buttons,
        _ => QuestionMode::TerminalOnly,
    }
}

/// The digit key that picks option `n` (1-based) in Claude Code's question menu.
pub fn option_key(n: usize) -> Option<&'static [u8]> {
    const KEYS: [&[u8]; 9] = [b"1", b"2", b"3", b"4", b"5", b"6", b"7", b"8", b"9"];
    n.checked_sub(1).and_then(|i| KEYS.get(i).copied())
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

    fn question(multi: bool, options: usize) -> Question {
        Question {
            header: None,
            question: "q".into(),
            options: (0..options)
                .map(|i| crate::chat::QuestionOption { label: i.to_string(), description: None })
                .collect(),
            multi_select: multi,
        }
    }

    #[test]
    fn question_mode_is_safe_only_for_one_single_select_question() {
        assert_eq!(question_mode(&[question(false, 3)]), QuestionMode::Buttons);
        assert_eq!(question_mode(&[question(false, 9)]), QuestionMode::Buttons);
        assert_eq!(question_mode(&[question(false, 10)]), QuestionMode::TerminalOnly);
        assert_eq!(question_mode(&[question(true, 3)]), QuestionMode::TerminalOnly);
        assert_eq!(question_mode(&[question(false, 2), question(false, 2)]), QuestionMode::TerminalOnly);
        assert_eq!(question_mode(&[]), QuestionMode::TerminalOnly);
    }

    #[test]
    fn option_keys_are_digits_1_to_9() {
        assert_eq!(option_key(0), None);
        assert_eq!(option_key(1), Some(&b"1"[..]));
        assert_eq!(option_key(9), Some(&b"9"[..]));
        assert_eq!(option_key(10), None);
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
