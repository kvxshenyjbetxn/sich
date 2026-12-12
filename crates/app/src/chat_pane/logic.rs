//! Pure decisions of the chat view: when it is available, which mode a pane shows, and which
//! bytes the chat buttons send to the terminal.

use std::path::{Path, PathBuf};

use gpui_kit::ImageFormat;
use sich_proto::{AgentKind, AgentState, AgentStatus};

use crate::chat::Question;
use crate::paste_image::path_text;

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

/// Something to send: non-blank text or at least one attachment.
pub fn should_send(text: &str, has_attachments: bool) -> bool {
    has_attachments || !text.trim().is_empty()
}

/// The message typed into the terminal: attachment paths (quoted when needed), then the text.
pub fn compose_message(attachments: &[PathBuf], text: &str) -> String {
    let mut parts: Vec<String> = attachments.iter().map(|p| path_text(p)).collect();
    let text = text.trim_end();
    if !text.trim().is_empty() {
        parts.push(text.to_string());
    }
    parts.join(" ")
}

/// File name shown on an attachment chip.
pub fn attachment_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

const IMAGE_EXTS: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "bmp"];

/// Image files get a thumbnail; any other attachment shows an icon and its name.
pub fn is_image_path(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| IMAGE_EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Adds `new` paths to `list`, skipping duplicates.
pub fn add_attachments(list: &mut Vec<PathBuf>, new: impl IntoIterator<Item = PathBuf>) {
    for path in new {
        if !list.contains(&path) {
            list.push(path);
        }
    }
}

/// gpui image format of a transcript media type; `None` for formats it cannot render.
pub fn image_format(media_type: &str) -> Option<ImageFormat> {
    Some(match media_type.trim().to_ascii_lowercase().as_str() {
        "image/png" => ImageFormat::Png,
        "image/jpeg" | "image/jpg" => ImageFormat::Jpeg,
        "image/gif" => ImageFormat::Gif,
        "image/webp" => ImageFormat::Webp,
        "image/bmp" => ImageFormat::Bmp,
        _ => return None,
    })
}

/// One entry of a picker: the argument of the slash command and its label. `Default`/`auto`
/// get a translated label instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    pub alias: &'static str,
    pub label: &'static str,
}

/// `/model` aliases offered in the toolbar. "default" is last (shown after a separator).
pub const MODEL_CHOICES: [Choice; 6] = [
    Choice { alias: "opus", label: "Opus" },
    Choice { alias: "sonnet", label: "Sonnet" },
    Choice { alias: "haiku", label: "Haiku" },
    Choice { alias: "fable", label: "Fable" },
    Choice { alias: "opusplan", label: "Opus Plan" },
    Choice { alias: "default", label: "default" },
];

/// `/effort` levels. "auto" is last (shown after a separator) and clears the saved level.
pub const EFFORT_CHOICES: [Choice; 6] = [
    Choice { alias: "low", label: "low" },
    Choice { alias: "medium", label: "medium" },
    Choice { alias: "high", label: "high" },
    Choice { alias: "xhigh", label: "xhigh" },
    Choice { alias: "max", label: "max" },
    Choice { alias: "auto", label: "auto" },
];

/// The slash command for a model alias; `None` when the alias is not a known choice.
pub fn model_command(alias: &str) -> Option<String> {
    MODEL_CHOICES.iter().any(|c| c.alias == alias).then(|| format!("/model {alias}"))
}

/// The slash command for an effort level; `None` when the level is not a known choice.
pub fn effort_command(level: &str) -> Option<String> {
    EFFORT_CHOICES.iter().any(|c| c.alias == level).then(|| format!("/effort {level}"))
}

/// The alias of the model family in use, from a raw model id ("claude-opus-5-5",
/// "claude-sonnet-5-5[1m]"). Unknown ids give `None`.
pub fn current_model_choice(model_id: Option<&str>) -> Option<&'static str> {
    let id = model_id?.to_ascii_lowercase();
    ["opus", "sonnet", "haiku", "fable"].into_iter().find(|family| id.contains(family))
}

/// The effort level in use (`auto` is never "current": it only clears the saved level).
pub fn current_effort_choice(effort: Option<&str>) -> Option<&'static str> {
    let effort = effort?.trim().to_ascii_lowercase();
    EFFORT_CHOICES.iter().filter(|c| c.alias != "auto").find(|c| c.alias == effort).map(|c| c.alias)
}

/// A slash command typed mid-turn would be queued as a message or hit an open menu.
pub fn pickers_enabled(state: Option<AgentState>) -> bool {
    !matches!(state, Some(AgentState::Working | AgentState::Waiting))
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
        assert!(should_send("hi", false));
        assert!(should_send("  hi \n", false));
        assert!(!should_send("", false));
        assert!(!should_send(" \n\t ", false));
    }

    #[test]
    fn attachments_alone_can_be_sent() {
        assert!(should_send("", true));
        assert!(should_send("  ", true));
        assert!(should_send("hi", true));
    }

    #[test]
    fn message_is_paths_then_text() {
        let a = PathBuf::from("C:\\t\\a.png");
        let b = PathBuf::from("C:\\My Dir\\b.txt");
        assert_eq!(compose_message(&[], "hi  \n"), "hi");
        assert_eq!(compose_message(&[a.clone()], "look"), "C:\\t\\a.png look");
        assert_eq!(compose_message(&[a.clone(), b.clone()], "x"), "C:\\t\\a.png \"C:\\My Dir\\b.txt\" x");
        assert_eq!(compose_message(&[b], "  "), "\"C:\\My Dir\\b.txt\"");
        assert_eq!(compose_message(&[a], ""), "C:\\t\\a.png");
    }

    #[test]
    fn attachment_helpers() {
        assert!(is_image_path(Path::new("/x/a.PNG")));
        assert!(is_image_path(Path::new("a.jpeg")));
        assert!(!is_image_path(Path::new("a.txt")));
        assert!(!is_image_path(Path::new("png")));
        assert_eq!(attachment_name(Path::new("/x/y/a.png")), "a.png");
        let mut list = vec![PathBuf::from("/a")];
        add_attachments(&mut list, [PathBuf::from("/a"), PathBuf::from("/b"), PathBuf::from("/b")]);
        assert_eq!(list, vec![PathBuf::from("/a"), PathBuf::from("/b")]);
    }

    #[test]
    fn media_types_map_to_formats() {
        assert_eq!(image_format("image/png"), Some(ImageFormat::Png));
        assert_eq!(image_format("IMAGE/JPEG"), Some(ImageFormat::Jpeg));
        assert_eq!(image_format("image/jpg"), Some(ImageFormat::Jpeg));
        assert_eq!(image_format("image/gif"), Some(ImageFormat::Gif));
        assert_eq!(image_format("image/webp"), Some(ImageFormat::Webp));
        assert_eq!(image_format("image/bmp"), Some(ImageFormat::Bmp));
        assert_eq!(image_format("image/tiff"), None);
        assert_eq!(image_format("text/plain"), None);
        assert_eq!(image_format(""), None);
    }

    #[test]
    fn picker_tables_and_commands() {
        assert_eq!(MODEL_CHOICES.last().unwrap().alias, "default");
        assert_eq!(EFFORT_CHOICES.last().unwrap().alias, "auto");
        assert_eq!(model_command("opusplan").as_deref(), Some("/model opusplan"));
        assert_eq!(model_command("default").as_deref(), Some("/model default"));
        assert_eq!(model_command("gpt"), None);
        assert_eq!(model_command("opus; rm"), None);
        assert_eq!(effort_command("xhigh").as_deref(), Some("/effort xhigh"));
        assert_eq!(effort_command("auto").as_deref(), Some("/effort auto"));
        assert_eq!(effort_command("ultra"), None);
        for c in MODEL_CHOICES.iter().chain(&EFFORT_CHOICES) {
            assert!(!c.alias.is_empty() && !c.label.is_empty() && !c.alias.contains(' '));
        }
    }

    #[test]
    fn current_choices_are_derived_from_ids() {
        assert_eq!(current_model_choice(Some("claude-opus-5-5")), Some("opus"));
        assert_eq!(current_model_choice(Some("claude-sonnet-5-5[1m]")), Some("sonnet"));
        assert_eq!(current_model_choice(Some("Claude-Haiku-4")), Some("haiku"));
        assert_eq!(current_model_choice(Some("claude-fable-1")), Some("fable"));
        assert_eq!(current_model_choice(Some("gpt-5")), None);
        assert_eq!(current_model_choice(None), None);
        assert_eq!(current_effort_choice(Some("high")), Some("high"));
        assert_eq!(current_effort_choice(Some(" XHigh ")), Some("xhigh"));
        assert_eq!(current_effort_choice(Some("auto")), None);
        assert_eq!(current_effort_choice(Some("weird")), None);
        assert_eq!(current_effort_choice(None), None);
    }

    #[test]
    fn pickers_are_disabled_while_claude_works_or_waits() {
        assert!(!pickers_enabled(Some(AgentState::Working)));
        assert!(!pickers_enabled(Some(AgentState::Waiting)));
        assert!(pickers_enabled(Some(AgentState::Idle)));
        assert!(pickers_enabled(Some(AgentState::Done)));
        assert!(pickers_enabled(Some(AgentState::Failed)));
        assert!(pickers_enabled(None));
    }

    #[test]
    fn enter_sends_and_shift_enter_adds_a_line() {
        assert_eq!(composer_action(true, false), Some(ComposerAction::Send));
        assert_eq!(composer_action(true, true), Some(ComposerAction::Newline));
        assert_eq!(composer_action(false, false), None);
        assert_eq!(composer_action(false, true), None);
    }
}
