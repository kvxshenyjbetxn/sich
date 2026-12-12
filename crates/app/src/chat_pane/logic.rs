//! Pure decisions of the chat view: when it is available, which mode a pane shows, and which
//! bytes the chat buttons send to the terminal.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use gpui_kit::ImageFormat;
use sich_proto::{AgentKind, AgentState, AgentStatus};

use crate::chat::{ChatItem, NoticeKind, Question};
use crate::paste_image::path_text;

/// Hide Claude's standalone paste delimiters only once their matching end is known.
pub fn strip_paste_markers(text: &str) -> Cow<'_, str> {
    if !text.contains("<pasted_content ") {
        return Cow::Borrowed(text);
    }
    let mut lines: Vec<_> = text.split_inclusive('\n').collect();
    let mut open = Vec::new();
    for ix in 0..lines.len() {
        let raw = lines[ix];
        let line = raw.strip_suffix("\r\n").or_else(|| raw.strip_suffix('\n')).unwrap_or(raw);
        let closing = line.starts_with("</");
        let prefix = if closing { "</pasted_content id=\"" } else { "<pasted_content id=\"" };
        let Some(id) = line.strip_prefix(prefix).and_then(|s| s.strip_suffix("\">")) else { continue };
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if !closing {
            open.push((id, ix));
        } else if let Some((_, start)) = open.pop_if(|(key, _)| *key == id) {
            lines[start] = "";
            lines[ix] = "";
        }
    }
    let mut result = lines.concat();
    // A final delimiter with no line ending also owns the separator just before it.
    if !text.ends_with('\n') && result.ends_with('\n') {
        result.pop();
        if result.ends_with('\r') {
            result.pop();
        }
    }
    Cow::Owned(result)
}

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
    /// One single-choice question: clicking an option sends its digit at once.
    Instant,
    /// Choose in the card, then send the whole answer step by step.
    Form,
    /// Nothing to choose from or too many options for one digit key: answer in the terminal.
    TerminalOnly,
}

pub fn question_mode(questions: &[Question]) -> QuestionMode {
    // "Other" sits on the row after the last option and needs a digit too.
    if questions.is_empty() || questions.iter().any(|q| q.options.is_empty() || q.options.len() > 8) {
        return QuestionMode::TerminalOnly;
    }
    match questions {
        [q] if !q.multi_select => QuestionMode::Instant,
        _ => QuestionMode::Form,
    }
}

/// The user's answer to one question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuestionAnswer {
    /// Option index (0-based) of a single-choice question.
    Single(usize),
    /// Free text typed into "Other" of a single-choice question.
    SingleOther(String),
    /// Options (0-based) ticked on a multi-select question, plus optional "Other" text.
    Multi { picked: Vec<usize>, other: Option<String> },
}

/// One write into the terminal. Steps must reach the PTY separately, with a pause between them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyStep {
    Bytes(Vec<u8>),
    /// Text sent as a bracketed paste.
    Paste(String),
}

/// Pause between two steps: Claude Code drops keys that arrive in one chunk.
pub const KEY_STEP_DELAY: std::time::Duration = std::time::Duration::from_millis(200);

/// Single line of text safe to paste into Claude's inline field: line breaks and tabs become
/// spaces, other control characters (ESC included, so the paste cannot be closed early) go away.
pub fn sanitize_other(text: &str) -> String {
    let cleaned: String = text
        .chars()
        .filter_map(|c| match c {
            '\r' | '\n' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    cleaned.trim().to_string()
}

/// The digit key of the 0-based row `index`; `None` past 9.
fn row_digit(index: usize) -> Option<Vec<u8>> {
    option_key(index + 1).map(|k| k.to_vec())
}

/// The key steps that answer every question, in order, finishing with the review tab's Enter
/// when there are 2+ questions. `None` when the answers do not fit the questions or are unfinished.
pub fn answer_steps(questions: &[Question], answers: &[QuestionAnswer]) -> Option<Vec<KeyStep>> {
    if questions.is_empty() || questions.len() != answers.len() {
        return None;
    }
    let many = questions.len() > 1;
    let mut steps = Vec::new();
    for (q, answer) in questions.iter().zip(answers) {
        let other_row = q.options.len();
        match (q.multi_select, answer) {
            (false, QuestionAnswer::Single(k)) => {
                if *k >= q.options.len() {
                    return None;
                }
                steps.push(KeyStep::Bytes(row_digit(*k)?));
            }
            (false, QuestionAnswer::SingleOther(text)) => {
                let text = sanitize_other(text);
                if text.is_empty() {
                    return None;
                }
                steps.push(KeyStep::Bytes(row_digit(other_row)?));
                steps.push(KeyStep::Paste(text));
                steps.push(KeyStep::Bytes(b"\r".to_vec()));
            }
            (true, QuestionAnswer::Multi { picked, other }) => {
                let mut picked = picked.clone();
                picked.sort_unstable();
                picked.dedup();
                if picked.iter().any(|&k| k >= q.options.len()) {
                    return None;
                }
                let other = match other {
                    Some(text) => {
                        let text = sanitize_other(text);
                        if text.is_empty() {
                            return None;
                        }
                        Some(text)
                    }
                    None => None,
                };
                if picked.is_empty() && other.is_none() {
                    return None;
                }
                for k in picked {
                    steps.push(KeyStep::Bytes(row_digit(k)?));
                }
                let has_other = other.is_some();
                if let Some(text) = other {
                    steps.push(KeyStep::Bytes(row_digit(other_row)?));
                    steps.push(KeyStep::Paste(text));
                }
                steps.push(KeyStep::Bytes(b"\t".to_vec()));
                // Typed "Other" text keeps focus on the Next row; the only question has a Submit row.
                if has_other || !many {
                    steps.push(KeyStep::Bytes(b"\r".to_vec()));
                }
            }
            _ => return None,
        }
    }
    if many {
        steps.push(KeyStep::Bytes(b"\r".to_vec()));
    }
    Some(steps)
}

/// Every question has a valid answer.
pub fn answers_complete(questions: &[Question], answers: &[Option<QuestionAnswer>]) -> bool {
    let Some(answers) = answers.iter().cloned().collect::<Option<Vec<_>>>() else { return false };
    answer_steps(questions, &answers).is_some()
}

/// What the user has clicked/typed for one question so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuestionDraft {
    /// Chosen option of a single-choice question.
    pub single: Option<usize>,
    /// Ticked options of a multi-select question.
    pub multi: std::collections::BTreeSet<usize>,
    /// The "Other" row is selected (single) or ticked (multi).
    pub other_on: bool,
}

impl QuestionDraft {
    /// Selects option `i` of a single-choice question (clears "Other").
    pub fn select(&mut self, i: usize) {
        self.single = Some(i);
        self.other_on = false;
    }

    /// Selects the "Other" row of a single-choice question.
    pub fn select_other(&mut self) {
        self.single = None;
        self.other_on = true;
    }

    /// Ticks or unticks option `i` of a multi-select question.
    pub fn toggle(&mut self, i: usize) {
        if !self.multi.remove(&i) {
            self.multi.insert(i);
        }
    }

    pub fn toggle_other(&mut self) {
        self.other_on = !self.other_on;
    }

    /// The answer so far; `other_text` is the content of the "Other" input.
    pub fn answer(&self, q: &Question, other_text: &str) -> Option<QuestionAnswer> {
        if q.multi_select {
            let other = self.other_on.then(|| other_text.to_string());
            if self.multi.is_empty() && other.is_none() {
                return None;
            }
            return Some(QuestionAnswer::Multi { picked: self.multi.iter().copied().collect(), other });
        }
        if self.other_on {
            return Some(QuestionAnswer::SingleOther(other_text.to_string()));
        }
        self.single.map(QuestionAnswer::Single)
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

/// An attached file and the placeholder token that stands for it inside the composer text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    pub token: String,
    pub path: PathBuf,
}

/// The placeholder of the `n`-th (1-based) attachment: `[Image #n]` or `[File #n: name]`.
pub fn attachment_token(n: usize, path: &Path) -> String {
    if is_image_path(path) { format!("[Image #{n}]") } else { format!("[File #{n}: {}]", attachment_name(path)) }
}

/// The text to insert at byte `offset` of `text` for `token`, and how many bytes the caret must
/// step back from the end of the inserted text so it sits right after the token. A space is added
/// on a side only when a non-whitespace character touches the token there.
pub fn token_insertion(text: &str, offset: usize, token: &str) -> (String, usize) {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = text[..offset].chars().next_back();
    let after = text[offset..].chars().next();
    let lead = before.is_some_and(|c| !c.is_whitespace());
    let trail = after.is_some_and(|c| !c.is_whitespace());
    let piece = format!("{}{token}{}", if lead { " " } else { "" }, if trail { " " } else { "" });
    (piece, usize::from(trail))
}

/// `text` with `token` inserted at byte `offset` (see [`token_insertion`]) and the byte offset of
/// the caret right after the token.
#[cfg(test)]
pub fn insert_token(text: &str, offset: usize, token: &str) -> (String, usize) {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let (piece, back) = token_insertion(text, offset, token);
    let caret = offset + piece.len() - back;
    (format!("{}{piece}{}", &text[..offset], &text[offset..]), caret)
}

/// Byte range to delete to take the first `token` out of `text`, including one neighbouring space
/// when removing the token alone would leave a double space (or a stray space at an edge).
pub fn token_removal_range(text: &str, token: &str) -> Option<std::ops::Range<usize>> {
    if token.is_empty() {
        return None;
    }
    let start = text.find(token)?;
    let end = start + token.len();
    let left_space = text[..start].ends_with(' ');
    let right_space = text[end..].starts_with(' ');
    Some(if right_space && (left_space || start == 0) {
        start..end + 1
    } else if left_space && end == text.len() {
        start - 1..end
    } else {
        start..end
    })
}

/// `text` without any occurrence of `token` (tidied like [`token_removal_range`]).
pub fn remove_token(text: &str, token: &str) -> String {
    let mut out = text.to_string();
    while let Some(range) = token_removal_range(&out, token) {
        out.replace_range(range, "");
    }
    out
}

/// Where a caret at byte `cursor` ends up after `removed` was deleted from the text.
pub fn cursor_after_removal(cursor: usize, removed: &std::ops::Range<usize>) -> usize {
    if cursor >= removed.end {
        cursor - removed.len()
    } else {
        cursor.min(removed.start)
    }
}

/// Drops the attachments whose token is no longer in `text`. Returns whether anything was dropped.
pub fn retain_present(attachments: &mut Vec<Attachment>, text: &str) -> bool {
    let before = attachments.len();
    attachments.retain(|a| text.contains(a.token.as_str()));
    attachments.len() != before
}

/// The text without any attachment token: what the user typed besides the attachments.
pub fn strip_tokens(attachments: &[Attachment], text: &str) -> String {
    attachments.iter().fold(text.to_string(), |acc, a| remove_token(&acc, &a.token))
}

/// The message typed into the terminal: every attachment token of `text` replaced in place by its
/// path (quoted when needed). Attachments whose token is gone are left out.
pub fn compose_message(attachments: &[Attachment], text: &str) -> String {
    // (start, end, attachment) of every token occurrence, in text order, overlaps dropped.
    let mut hits: Vec<(usize, usize, usize)> = Vec::new();
    for (i, a) in attachments.iter().enumerate() {
        if a.token.is_empty() {
            continue;
        }
        hits.extend(text.match_indices(a.token.as_str()).map(|(at, m)| (at, at + m.len(), i)));
    }
    hits.sort_unstable();
    let mut out = String::new();
    let mut pos = 0;
    for (start, end, i) in hits {
        if start < pos {
            continue;
        }
        out.push_str(&text[pos..start]);
        out.push_str(&path_text(&attachments[i].path));
        pos = end;
    }
    out.push_str(&text[pos..]);
    let out = out.trim_end();
    if out.trim().is_empty() { String::new() } else { out.to_string() }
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

fn non_blank(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
}

/// A readable model name from an id or alias: "claude-opus-5-5" gives "Opus 5.5",
/// "claude-sonnet-5-5[1m]" gives "Sonnet 5.5 (1M)", "opusplan" gives "Opus Plan". "default" and
/// blanks give `None`; unknown ids come back trimmed as they were.
pub fn pretty_model(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    // A trailing "[1m]" style context suffix.
    let (base, suffix) = match lower.find('[') {
        Some(i) if lower.ends_with(']') => {
            let inner = lower[i + 1..lower.len() - 1].trim().to_ascii_uppercase();
            (&lower[..i], if inner.is_empty() { String::new() } else { format!(" ({inner})") })
        }
        _ => (lower.as_str(), String::new()),
    };
    let base = base.trim();
    match base {
        "default" => return None,
        "opusplan" => return Some(format!("Opus Plan{suffix}")),
        "opus" | "sonnet" | "haiku" | "fable" => return Some(format!("{}{suffix}", capitalize(base))),
        _ => {}
    }
    let Some(rest) = base.strip_prefix("claude-") else {
        return Some(trimmed.to_string());
    };
    let mut parts: Vec<&str> = rest.split('-').filter(|p| !p.is_empty()).collect();
    if parts.len() > 1 && parts.last().is_some_and(|p| p.len() == 8 && p.bytes().all(|b| b.is_ascii_digit())) {
        parts.pop();
    }
    let Some((family, version)) = parts.split_first() else {
        return Some(trimmed.to_string());
    };
    let family_ok = family.bytes().all(|b| b.is_ascii_alphabetic());
    if !family_ok || !version.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
        return Some(trimmed.to_string());
    }
    let mut out = capitalize(family);
    if !version.is_empty() {
        out.push(' ');
        out.push_str(&version.join("."));
    }
    out.push_str(&suffix);
    Some(out)
}

/// The model the toolbar chip shows: the first non-blank of the hook model, the status line's
/// display name (verbatim), its model id, the transcript's model and the user's settings alias.
/// Ids and aliases are prettified.
pub fn chip_model(
    hook: Option<&str>,
    ctx_name: Option<&str>,
    ctx_id: Option<&str>,
    transcript: Option<&str>,
    settings: Option<&str>,
) -> Option<String> {
    if let Some(m) = non_blank(hook).and_then(pretty_model) {
        return Some(m);
    }
    if let Some(name) = non_blank(ctx_name) {
        return Some(name.to_string());
    }
    [ctx_id, transcript, settings].into_iter().find_map(|m| non_blank(m).and_then(pretty_model))
}

/// `Some(level)` (lowercase) when `s` is a real effort level.
fn effort_level(s: Option<&str>) -> Option<String> {
    let level = non_blank(s)?.to_ascii_lowercase();
    EFFORT_CHOICES.iter().any(|c| c.alias == level && c.alias != "auto").then_some(level)
}

/// The effort the chip shows: the status line's level, else the last `/effort <level>` of the
/// transcript, else the `effortLevel` of the user's settings. A transcript `/effort auto` means
/// the saved level was cleared, so it gives `None` without consulting the settings. Other
/// arguments (`status`, junk) are ignored.
pub fn chip_effort(ctx: Option<&str>, transcript_cmd: Option<&str>, settings: Option<&str>) -> Option<String> {
    if let Some(level) = effort_level(ctx) {
        return Some(level);
    }
    if let Some(level) = effort_level(transcript_cmd) {
        return Some(level);
    }
    if non_blank(transcript_cmd).is_some_and(|c| c.eq_ignore_ascii_case("auto")) {
        return None;
    }
    effort_level(settings)
}

/// The text after `/<name> ` of a slash-command notice.
fn command_arg<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let rest = text.trim().strip_prefix('/')?.strip_prefix(name)?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    Some(rest.trim())
}

fn slash_arg<'a>(item: &'a ChatItem, name: &str) -> Option<&'a str> {
    match item {
        ChatItem::Notice(n) if n.kind == NoticeKind::SlashCommand => command_arg(&n.text, name),
        _ => None,
    }
}

/// The first word (lowercase) after the last `/effort` command of the conversation.
pub fn last_effort_command(items: &[ChatItem]) -> Option<String> {
    items.iter().rev().find_map(|i| slash_arg(i, "effort")).and_then(|a| a.split_whitespace().next()).map(str::to_ascii_lowercase)
}

/// The alias of a `/model X` command that came after the last assistant reply (the new model is
/// not in the transcript until Claude answers).
pub fn last_model_command_after_reply(items: &[ChatItem]) -> Option<String> {
    items
        .iter()
        .rev()
        .take_while(|i| !matches!(i, ChatItem::Assistant(_)))
        .find_map(|i| slash_arg(i, "model"))
        .and_then(|a| a.split_whitespace().next())
        .map(String::from)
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
    fn question_mode_picks_the_way_to_answer() {
        assert_eq!(question_mode(&[question(false, 3)]), QuestionMode::Instant);
        assert_eq!(question_mode(&[question(false, 8)]), QuestionMode::Instant);
        assert_eq!(question_mode(&[question(false, 9)]), QuestionMode::TerminalOnly);
        assert_eq!(question_mode(&[question(true, 3)]), QuestionMode::Form);
        assert_eq!(question_mode(&[question(true, 9)]), QuestionMode::TerminalOnly);
        assert_eq!(question_mode(&[question(false, 2), question(false, 2)]), QuestionMode::Form);
        assert_eq!(question_mode(&[question(false, 2), question(false, 0)]), QuestionMode::TerminalOnly);
        assert_eq!(question_mode(&[question(false, 0)]), QuestionMode::TerminalOnly);
        assert_eq!(question_mode(&[]), QuestionMode::TerminalOnly);
    }

    fn b(s: &str) -> KeyStep {
        KeyStep::Bytes(s.as_bytes().to_vec())
    }

    fn p(s: &str) -> KeyStep {
        KeyStep::Paste(s.to_string())
    }

    #[test]
    fn steps_for_one_single_choice() {
        let qs = [question(false, 3)];
        assert_eq!(answer_steps(&qs, &[QuestionAnswer::Single(1)]), Some(vec![b("2")]));
    }

    #[test]
    fn steps_for_one_single_other() {
        let qs = [question(false, 3)];
        let a = [QuestionAnswer::SingleOther("  Піца\n".into())];
        assert_eq!(answer_steps(&qs, &a), Some(vec![b("4"), p("Піца"), b("\r")]));
    }

    #[test]
    fn steps_for_one_multi() {
        let qs = [question(true, 3)];
        let a = [QuestionAnswer::Multi { picked: vec![2, 0, 2], other: None }];
        assert_eq!(answer_steps(&qs, &a), Some(vec![b("1"), b("3"), b("\t"), b("\r")]));
    }

    #[test]
    fn steps_for_one_multi_with_other() {
        let qs = [question(true, 3)];
        let a = [QuestionAnswer::Multi { picked: vec![0], other: Some("x".into()) }];
        assert_eq!(answer_steps(&qs, &a), Some(vec![b("1"), b("4"), p("x"), b("\t"), b("\r")]));
        let only_other = [QuestionAnswer::Multi { picked: vec![], other: Some("x".into()) }];
        assert_eq!(answer_steps(&qs, &only_other), Some(vec![b("4"), p("x"), b("\t"), b("\r")]));
    }

    #[test]
    fn steps_for_single_then_multi() {
        let qs = [question(false, 3), question(true, 3)];
        let a = [QuestionAnswer::Single(1), QuestionAnswer::Multi { picked: vec![0, 2], other: None }];
        assert_eq!(answer_steps(&qs, &a), Some(vec![b("2"), b("1"), b("3"), b("\t"), b("\r")]));
    }

    #[test]
    fn steps_for_other_in_each_of_two_questions() {
        let qs = [question(false, 3), question(true, 3)];
        let a = [
            QuestionAnswer::SingleOther("Піца".into()),
            QuestionAnswer::Multi { picked: vec![], other: Some("Teal".into()) },
        ];
        assert_eq!(
            answer_steps(&qs, &a),
            Some(vec![b("4"), p("Піца"), b("\r"), b("4"), p("Teal"), b("\t"), b("\r"), b("\r")])
        );
    }

    #[test]
    fn steps_for_two_single_questions_end_on_the_review_tab() {
        let qs = [question(false, 2), question(false, 2)];
        let a = [QuestionAnswer::Single(0), QuestionAnswer::Single(1)];
        assert_eq!(answer_steps(&qs, &a), Some(vec![b("1"), b("2"), b("\r")]));
    }

    #[test]
    fn steps_reject_unfitting_answers() {
        let single = [question(false, 3)];
        let multi = [question(true, 3)];
        let m = |picked: Vec<usize>, other: Option<&str>| QuestionAnswer::Multi { picked, other: other.map(String::from) };
        // wrong count
        assert_eq!(answer_steps(&single, &[]), None);
        assert_eq!(answer_steps(&single, &[QuestionAnswer::Single(0), QuestionAnswer::Single(0)]), None);
        assert_eq!(answer_steps(&[], &[]), None);
        // wrong kind
        assert_eq!(answer_steps(&multi, &[QuestionAnswer::Single(0)]), None);
        assert_eq!(answer_steps(&multi, &[QuestionAnswer::SingleOther("x".into())]), None);
        assert_eq!(answer_steps(&single, &[m(vec![0], None)]), None);
        // out of range
        assert_eq!(answer_steps(&single, &[QuestionAnswer::Single(3)]), None);
        assert_eq!(answer_steps(&multi, &[m(vec![0, 3], None)]), None);
        // digit above 9
        let wide = [question(false, 9)];
        assert_eq!(answer_steps(&wide, &[QuestionAnswer::SingleOther("x".into())]), None);
        assert!(answer_steps(&wide, &[QuestionAnswer::Single(8)]).is_some());
        // empty
        assert_eq!(answer_steps(&multi, &[m(vec![], None)]), None);
        assert_eq!(answer_steps(&multi, &[m(vec![0], Some(" \n "))]), None);
        assert_eq!(answer_steps(&single, &[QuestionAnswer::SingleOther("\x1b".into())]), None);
    }

    #[test]
    fn sanitize_other_makes_one_safe_line() {
        assert_eq!(sanitize_other("  hi  "), "hi");
        assert_eq!(sanitize_other("a\nb\r\tc"), "a b  c");
        assert_eq!(sanitize_other("x\x1b[201~y\x07"), "x[201~y");
        assert_eq!(sanitize_other("Піца \u{1f355}"), "Піца \u{1f355}");
        assert_eq!(sanitize_other("\x1b\x00"), "");
    }

    #[test]
    fn answers_complete_needs_every_valid_answer() {
        let qs = [question(false, 2), question(true, 2)];
        let ok = [Some(QuestionAnswer::Single(0)), Some(QuestionAnswer::Multi { picked: vec![1], other: None })];
        assert!(answers_complete(&qs, &ok));
        assert!(!answers_complete(&qs, &[ok[0].clone(), None]));
        assert!(!answers_complete(&qs, &ok[..1]));
        let empty_other = [Some(QuestionAnswer::SingleOther("  ".into())), ok[1].clone()];
        assert!(!answers_complete(&qs, &empty_other));
    }

    #[test]
    fn draft_builds_answers() {
        let single = question(false, 3);
        let multi = question(true, 3);
        let mut d = QuestionDraft::default();
        assert_eq!(d.answer(&single, ""), None);
        d.select(2);
        assert_eq!(d.answer(&single, ""), Some(QuestionAnswer::Single(2)));
        d.select_other();
        assert_eq!(d.answer(&single, "hey"), Some(QuestionAnswer::SingleOther("hey".into())));
        d.select(0);
        assert_eq!(d.answer(&single, "hey"), Some(QuestionAnswer::Single(0)));

        let mut m = QuestionDraft::default();
        assert_eq!(m.answer(&multi, ""), None);
        m.toggle(2);
        m.toggle(0);
        assert_eq!(m.answer(&multi, ""), Some(QuestionAnswer::Multi { picked: vec![0, 2], other: None }));
        m.toggle(2);
        m.toggle_other();
        assert_eq!(
            m.answer(&multi, "z"),
            Some(QuestionAnswer::Multi { picked: vec![0], other: Some("z".into()) })
        );
        m.toggle(0);
        m.toggle_other();
        assert_eq!(m.answer(&multi, ""), None);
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

    fn att(token: &str, path: &str) -> Attachment {
        Attachment { token: token.into(), path: PathBuf::from(path) }
    }

    #[test]
    fn tokens_are_named_by_kind() {
        assert_eq!(attachment_token(1, Path::new("/x/a.PNG")), "[Image #1]");
        assert_eq!(attachment_token(12, Path::new("shot.jpeg")), "[Image #12]");
        assert_eq!(attachment_token(2, Path::new("/x/notes.txt")), "[File #2: notes.txt]");
        assert_eq!(attachment_token(3, Path::new("/x/my file.rs")), "[File #3: my file.rs]");
    }

    #[test]
    fn token_insertion_spacing() {
        // start, empty, end, after whitespace and newline: no spaces needed
        assert_eq!(insert_token("", 0, "[T]"), ("[T]".into(), 3));
        assert_eq!(insert_token("hi ", 3, "[T]"), ("hi [T]".into(), 6));
        assert_eq!(insert_token("hi\n", 3, "[T]"), ("hi\n[T]".into(), 6));
        // glued to the previous word
        assert_eq!(insert_token("hi", 2, "[T]"), ("hi [T]".into(), 6));
        // glued to the next word
        assert_eq!(insert_token("hi", 0, "[T]"), ("[T] hi".into(), 3));
        // in the middle of a word: both sides
        assert_eq!(insert_token("abcd", 2, "[T]"), ("ab [T] cd".into(), 6));
        // between two spaces
        assert_eq!(insert_token("a  b", 2, "[T]"), ("a [T] b".into(), 5));
        // out of range offsets clamp
        assert_eq!(insert_token("ab", 99, "[T]"), ("ab [T]".into(), 6));
    }

    #[test]
    fn token_insertion_with_utf8_offsets() {
        let text = "привіт світ";
        // byte offset inside a two-byte char floors to the boundary
        let (t, caret) = insert_token(text, 3, "[T]");
        assert_eq!(t, "п [T] ривіт світ");
        assert_eq!(&t[..caret], "п [T]");
        let end = text.len();
        let (t, caret) = insert_token(text, end, "[T]");
        assert_eq!(t, "привіт світ [T]");
        assert_eq!(caret, t.len());
        let space = "привіт ".len();
        let (t, caret) = insert_token(text, space, "[T]");
        assert_eq!(t, "привіт [T] світ");
        assert_eq!(&t[..caret], "привіт [T]");
    }

    #[test]
    fn token_insertion_piece_and_caret_step() {
        assert_eq!(token_insertion("ab", 1, "[T]"), (" [T] ".to_string(), 1));
        assert_eq!(token_insertion("a ", 2, "[T]"), ("[T]".to_string(), 0));
    }

    #[test]
    fn token_removal_tidies_spaces() {
        assert_eq!(remove_token("a [T] b", "[T]"), "a b");
        assert_eq!(remove_token("[T] b", "[T]"), "b");
        assert_eq!(remove_token("a [T]", "[T]"), "a");
        assert_eq!(remove_token("[T]", "[T]"), "");
        assert_eq!(remove_token("a\n[T]\nb", "[T]"), "a\n\nb");
        assert_eq!(remove_token("a[T]b", "[T]"), "ab");
        assert_eq!(remove_token("a [T] b [T] c", "[T]"), "a b c");
        assert_eq!(remove_token("no token", "[T]"), "no token");
        assert_eq!(remove_token("text", ""), "text");
        assert_eq!(remove_token("привіт [T] світ", "[T]"), "привіт світ");
    }

    #[test]
    fn caret_follows_a_removal() {
        assert_eq!(cursor_after_removal(10, &(2..5)), 7);
        assert_eq!(cursor_after_removal(5, &(2..5)), 2);
        assert_eq!(cursor_after_removal(3, &(2..5)), 2);
        assert_eq!(cursor_after_removal(1, &(2..5)), 1);
    }

    #[test]
    fn empty_or_edited_composer_removes_orphaned_attachments() {
        let mut files = vec![att("[Image #1]", "/a.png"), att("[Image #2]", "/b.png")];
        assert!(retain_present(&mut files, "[Image #] [Image #2]"));
        assert_eq!(files, vec![att("[Image #2]", "/b.png")]);
        assert!(retain_present(&mut files, ""));
        assert!(files.is_empty());
    }

    #[test]
    fn strips_only_paste_marker_lines_and_preserves_line_endings() {
        let block = "<pasted_content id=\"6f81\">\n  hello\nworld  \n</pasted_content id=\"6f81\">";
        assert_eq!(strip_paste_markers(block), "  hello\nworld  ");
        assert_eq!(strip_paste_markers(&format!("before\n{block}\nafter")), "before\n  hello\nworld  \nafter");
        let two = format!("{block}\nthen\n{}", block.replace("6f81", "ABC"));
        assert_eq!(strip_paste_markers(&two), "  hello\nworld  \nthen\n  hello\nworld  ");
        assert_eq!(strip_paste_markers(&block.replace('\n', "\r\n")), "  hello\r\nworld  ");
        assert_eq!(strip_paste_markers(&format!("{block}\n")), "  hello\nworld  \n");
    }

    #[test]
    fn leaves_plain_text_and_unpaired_or_malformed_markers_alone() {
        for text in [
            "plain\r\ntext\n",
            "<pasted_content id=\"a\">\nx\n</pasted_content id=\"b\">",
            "<pasted_content id=\"a\">\nx",
            "x\n</pasted_content id=\"a\">",
            "inline <pasted_content id=\"a\">\nx\n</pasted_content id=\"a\">",
            "<pasted_content id=\"zz\">\nx\n</pasted_content id=\"zz\">",
            "<pasted_content id=\"\">\nx\n</pasted_content id=\"\">",
        ] {
            assert_eq!(strip_paste_markers(text), text);
        }
    }

    #[test]
    fn attachments_survive_only_with_their_token() {
        let mut list = vec![att("[Image #1]", "/a.png"), att("[File #2: b.txt]", "/b.txt")];
        assert!(!retain_present(&mut list, "see [Image #1] and [File #2: b.txt]"));
        assert_eq!(list.len(), 2);
        assert!(retain_present(&mut list, "see [Image #1] only"));
        assert_eq!(list, vec![att("[Image #1]", "/a.png")]);
        // [Image #1] is not [Image #10]
        assert!(retain_present(&mut list, "[Image #10]"));
        assert!(list.is_empty());
        assert!(!retain_present(&mut list, ""));
    }

    #[test]
    fn strip_removes_every_token() {
        let list = vec![att("[Image #1]", "/a.png"), att("[File #2: b.txt]", "/b.txt")];
        assert_eq!(strip_tokens(&list, "look [Image #1] at [File #2: b.txt] now"), "look at now");
        assert_eq!(strip_tokens(&list, "[Image #1]"), "");
        assert_eq!(strip_tokens(&[], "keep [Image #1]"), "keep [Image #1]");
    }

    #[test]
    fn message_has_paths_in_place() {
        let a = att("[Image #1]", "C:\\t\\a.png");
        let b = att("[File #2: b.txt]", "C:\\My Dir\\b.txt");
        assert_eq!(compose_message(&[], "hi  \n"), "hi");
        assert_eq!(compose_message(&[a.clone()], "look [Image #1] here"), "look C:\\t\\a.png here");
        assert_eq!(compose_message(&[a.clone()], "[Image #1] look"), "C:\\t\\a.png look");
        assert_eq!(
            compose_message(&[a.clone(), b.clone()], "[File #2: b.txt] vs [Image #1]"),
            "\"C:\\My Dir\\b.txt\" vs C:\\t\\a.png"
        );
        assert_eq!(compose_message(&[b.clone()], "[File #2: b.txt] \n"), "\"C:\\My Dir\\b.txt\"");
        assert_eq!(compose_message(&[a.clone()], "[Image #1]"), "C:\\t\\a.png");
        // the same token twice is replaced twice
        assert_eq!(compose_message(&[a.clone()], "[Image #1] [Image #1]"), "C:\\t\\a.png C:\\t\\a.png");
        // Cyrillic around the token
        assert_eq!(compose_message(&[a.clone()], "дивись [Image #1] ось"), "дивись C:\\t\\a.png ось");
    }

    #[test]
    fn message_drops_missing_tokens_and_keeps_manual_ones() {
        let a = att("[Image #1]", "/a.png");
        // attachment whose token is gone is not sent
        assert_eq!(compose_message(&[a.clone()], "just text"), "just text");
        assert_eq!(compose_message(&[a.clone()], ""), "");
        // a token typed by hand without an attachment stays text
        assert_eq!(compose_message(&[], "see [Image #3]"), "see [Image #3]");
        assert_eq!(compose_message(&[a], "[Image #3] and [Image #1]"), "[Image #3] and /a.png");
    }

    #[test]
    fn attachment_helpers() {
        assert!(is_image_path(Path::new("/x/a.PNG")));
        assert!(is_image_path(Path::new("a.jpeg")));
        assert!(!is_image_path(Path::new("a.txt")));
        assert!(!is_image_path(Path::new("png")));
        assert_eq!(attachment_name(Path::new("/x/y/a.png")), "a.png");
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

    fn cmd(text: &str) -> ChatItem {
        ChatItem::Notice(crate::chat::Notice { key: text.into(), kind: NoticeKind::SlashCommand, text: text.into() })
    }

    fn reply() -> ChatItem {
        ChatItem::Assistant(crate::chat::AssistantMsg { key: "a".into(), markdown: String::new(), model: None, ts_ms: None })
    }

    #[test]
    fn pretty_model_names() {
        let p = |s: &str| pretty_model(s);
        assert_eq!(p("claude-opus-5-5").as_deref(), Some("Opus 5.5"));
        assert_eq!(p("Claude-Opus-5-5").as_deref(), Some("Opus 5.5"));
        assert_eq!(p("claude-sonnet-5-5[1m]").as_deref(), Some("Sonnet 5.5 (1M)"));
        assert_eq!(p("claude-haiku-4-5-20251001").as_deref(), Some("Haiku 4.5"));
        assert_eq!(p("claude-fable-5-2").as_deref(), Some("Fable 5.2"));
        assert_eq!(p("opus").as_deref(), Some("Opus"));
        assert_eq!(p("OPUS").as_deref(), Some("Opus"));
        assert_eq!(p("opusplan").as_deref(), Some("Opus Plan"));
        assert_eq!(p("sonnet[1m]").as_deref(), Some("Sonnet (1M)"));
        assert_eq!(p("default"), None);
        assert_eq!(p("  "), None);
        assert_eq!(p(""), None);
        assert_eq!(p(" gpt-5 ").as_deref(), Some("gpt-5"));
        assert_eq!(p("claude-").as_deref(), Some("claude-"));
    }

    #[test]
    fn chip_model_precedence() {
        let m = |a, b, c, d, e| chip_model(a, b, c, d, e);
        assert_eq!(m(Some("claude-opus-5-5"), Some("Sonnet 5"), None, None, None).as_deref(), Some("Opus 5.5"));
        assert_eq!(m(Some(" "), Some("Sonnet 5"), Some("claude-opus-5-5"), None, None).as_deref(), Some("Sonnet 5"));
        assert_eq!(m(None, Some(""), Some("claude-opus-5-5"), Some("x"), None).as_deref(), Some("Opus 5.5"));
        assert_eq!(m(None, None, Some(" "), Some("claude-haiku-4-5"), Some("opus")).as_deref(), Some("Haiku 4.5"));
        assert_eq!(m(None, None, None, None, Some("opus[1m]")).as_deref(), Some("Opus (1M)"));
        assert_eq!(m(None, None, None, None, Some("default")), None);
        assert_eq!(m(None, None, None, None, None), None);
    }

    #[test]
    fn chip_effort_precedence() {
        assert_eq!(chip_effort(Some(" HIGH "), Some("low"), Some("max")).as_deref(), Some("high"));
        assert_eq!(chip_effort(None, Some("Low"), Some("max")).as_deref(), Some("low"));
        assert_eq!(chip_effort(Some(""), None, Some("max")).as_deref(), Some("max"));
        assert_eq!(chip_effort(None, Some("status"), Some("medium")).as_deref(), Some("medium"));
        assert_eq!(chip_effort(None, Some("junk"), None), None);
        assert_eq!(chip_effort(None, None, Some("weird")), None);
        // `/effort auto` cleared the saved level: settings must not resurrect it.
        assert_eq!(chip_effort(None, Some("auto"), Some("max")), None);
        // But the live status line still wins.
        assert_eq!(chip_effort(Some("high"), Some("auto"), Some("max")).as_deref(), Some("high"));
    }

    #[test]
    fn effort_command_lookup() {
        let items = vec![cmd("/effort low"), reply(), cmd("/effort  HIGH extra"), cmd("/model opus")];
        assert_eq!(last_effort_command(&items).as_deref(), Some("high"));
        assert_eq!(last_effort_command(&items[..1]).as_deref(), Some("low"));
        assert_eq!(last_effort_command(&[cmd("/effortless x"), reply()]), None);
        assert_eq!(last_effort_command(&[cmd("/effort")]), None);
        assert_eq!(last_effort_command(&[]), None);
    }

    #[test]
    fn model_command_only_after_reply() {
        assert_eq!(last_model_command_after_reply(&[reply(), cmd("/model sonnet")]).as_deref(), Some("sonnet"));
        assert_eq!(last_model_command_after_reply(&[cmd("/model sonnet"), reply()]), None);
        assert_eq!(last_model_command_after_reply(&[cmd("/model opus"), cmd("/model haiku")]).as_deref(), Some("haiku"));
        assert_eq!(last_model_command_after_reply(&[reply(), cmd("/effort low")]), None);
        assert_eq!(last_model_command_after_reply(&[]), None);
    }
}
