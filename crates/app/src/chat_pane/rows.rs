//! Pure view-model decisions of the chat list: turn headers, tool icons and status, result
//! clipping, todo glyphs, list diffing and which transcript file the reader follows.

use std::path::{Path, PathBuf};

use gpui_kit::assets::IconName as Ic;
use sich_proto::AgentState;

use crate::chat::{ChatItem, SystemTitle, TodoStatus, ToolCall, ToolDetail};
use crate::i18n::{Language, Tr, tr};

/// Result text shows this many lines until the user asks for all of it.
pub const RESULT_LINES: usize = 20;
/// A diff longer than this is cut (a huge rewrite would build thousands of rows).
pub const DIFF_LINES: usize = 200;

/// For every item: true when it is the first assistant/thinking/tool row of a turn (the turn
/// starts after a user message or at the beginning). Notices and system rows never start a turn.
pub fn turn_starts(items: &[ChatItem]) -> Vec<bool> {
    let mut fresh = true;
    items
        .iter()
        .map(|item| match item {
            ChatItem::User(_) => {
                fresh = true;
                false
            }
            ChatItem::Assistant(_) | ChatItem::Thinking(_) | ChatItem::Tool(_) => std::mem::take(&mut fresh),
            ChatItem::Notice(_) | ChatItem::System(_) => false,
        })
        .collect()
}

pub fn tool_icon(detail: &ToolDetail) -> Ic {
    match detail {
        ToolDetail::Bash { .. } => Ic::Terminal,
        ToolDetail::Edit { .. } => Ic::FilePen,
        ToolDetail::Write { .. } => Ic::FilePlus,
        ToolDetail::Read { .. } => Ic::FileText,
        ToolDetail::Search { .. } => Ic::Search,
        ToolDetail::Todo(_) => Ic::ListTodo,
        ToolDetail::Task { .. } => Ic::Bot,
        ToolDetail::Web { .. } => Ic::Globe,
        ToolDetail::Question(_) => Ic::CircleQuestionMark,
        ToolDetail::Other { .. } => Ic::Wrench,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    /// No result yet and the agent works: spinner.
    Running,
    /// No result yet and the agent waits for the user: warning dot.
    NeedsApproval,
    /// No result and the agent is neither working nor waiting (stopped, interrupted).
    Stalled,
    Ok,
    Error,
}

pub fn tool_status(tool: &ToolCall, agent: Option<AgentState>) -> ToolStatus {
    match &tool.result {
        Some(result) if result.is_error => ToolStatus::Error,
        Some(_) => ToolStatus::Ok,
        None => match agent {
            Some(AgentState::Working) => ToolStatus::Running,
            Some(AgentState::Waiting) => ToolStatus::NeedsApproval,
            _ => ToolStatus::Stalled,
        },
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClippedResult {
    pub text: String,
    /// Lines not shown.
    pub hidden: usize,
    pub total: usize,
}

impl ClippedResult {
    /// The result has more than `RESULT_LINES` lines, so a show-all/collapse toggle makes sense.
    pub fn collapsible(&self) -> bool {
        self.total > RESULT_LINES
    }
}

pub fn clip_result(text: &str, show_all: bool) -> ClippedResult {
    let total = text.lines().count();
    if show_all || total <= RESULT_LINES {
        return ClippedResult { text: text.to_string(), hidden: 0, total };
    }
    let kept: Vec<&str> = text.lines().take(RESULT_LINES).collect();
    ClippedResult { text: kept.join("\n"), hidden: total - RESULT_LINES, total }
}

/// A row is open when its default state differs from the user's click. `toggled` is the
/// per-row "differs from the default" flag; the default is the "expand everything" setting.
pub fn is_open(default_open: bool, toggled: bool) -> bool {
    default_open != toggled
}

/// Result lines to show: all of them when everything is expanded or the user asked for all,
/// else `RESULT_LINES`. (`None` is no clip.)
pub fn result_clip(expand_all: bool, show_all: bool) -> Option<usize> {
    (!expand_all && !show_all).then_some(RESULT_LINES)
}

/// Thumbnail size: the natural size scaled down to `max_w` (never up), aspect kept. Unknown
/// dimensions give a `max_w` square.
pub fn fit_width(dims: Option<(u32, u32)>, max_w: f32) -> (f32, f32) {
    match dims {
        Some((w, h)) if w > 0 && h > 0 => {
            let width = (w as f32).min(max_w);
            (width, (width * h as f32 / w as f32).max(1.))
        }
        _ => (max_w, max_w),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TodoStyle {
    pub glyph: &'static str,
    pub bold: bool,
    pub muted: bool,
    pub strike: bool,
}

pub fn todo_style(status: TodoStatus) -> TodoStyle {
    match status {
        TodoStatus::Pending => TodoStyle { glyph: "\u{2610}", bold: false, muted: false, strike: false },
        TodoStatus::InProgress => TodoStyle { glyph: "\u{25D0}", bold: true, muted: false, strike: false },
        TodoStatus::Done => TodoStyle { glyph: "\u{2611}", bold: false, muted: true, strike: true },
    }
}

/// User text rendered through the markdown view: single newlines become hard breaks.
pub fn user_markdown(text: &str) -> String {
    text.trim_end().replace("\r\n", "\n").replace('\n', "  \n")
}

/// The "jump to latest" button shows once the list stopped following the tail.
pub fn show_jump(following: bool, item_count: usize) -> bool {
    !following && item_count > 0
}

/// Which list rows changed between two snapshots: `old_len` rows at `start` became `new_len`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Splice {
    pub start: usize,
    pub old_len: usize,
    pub new_len: usize,
}

/// `None` when both slices are identical.
pub fn diff_items(old: &[ChatItem], new: &[ChatItem]) -> Option<Splice> {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    if prefix == old.len() && prefix == new.len() {
        return None;
    }
    let max_suffix = old.len().min(new.len()) - prefix;
    let suffix = old.iter().rev().zip(new.iter().rev()).take(max_suffix).take_while(|(a, b)| a == b).count();
    Some(Splice { start: prefix, old_len: old.len() - prefix - suffix, new_len: new.len() - prefix - suffix })
}

/// The statusline hint can lag behind a new session (`/clear`, resume): it is only trusted when
/// its file name matches the current session id.
pub fn usable_hint<'a>(hint: Option<&'a Path>, session: Option<&str>) -> Option<&'a Path> {
    let hint = hint?;
    match session.map(str::trim).filter(|s| !s.is_empty()) {
        None => Some(hint),
        Some(id) => (hint.file_stem().and_then(|s| s.to_str()) == Some(id)).then_some(hint),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReaderPlan {
    Keep,
    Reopen(PathBuf),
    /// The session changed and its file is not there yet: forget the old conversation.
    Drop,
}

/// What to do with the current reader. `current` is its path and the session it was opened
/// for; `session` is the terminal's current session id; `resolved` is the transcript file found
/// now (None: not written yet).
pub fn plan_reader(
    current: Option<(&Path, Option<&str>)>,
    session: Option<&str>,
    resolved: Option<PathBuf>,
) -> ReaderPlan {
    match (current, resolved) {
        (Some((path, _)), Some(found)) if path == found => ReaderPlan::Keep,
        (_, Some(found)) => ReaderPlan::Reopen(found),
        (Some((_, opened_for)), None) if opened_for != session => ReaderPlan::Drop,
        (_, None) => ReaderPlan::Keep,
    }
}

/// What a code block's copy button puts on the clipboard: the code without the newline the fence
/// leaves at its end.
pub fn code_copy_text(code: &str) -> String {
    code.trim_end_matches(['\n', '\r']).to_string()
}

/// Identity of a code block for the "copied" flash: row key plus the code (identical blocks of one
/// row flash together, which is fine).
pub fn code_copy_id(row_key: &str, code: &str) -> String {
    format!("{row_key}\u{1}{code}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn code_copy_drops_only_the_trailing_newlines() {
        assert_eq!(code_copy_text("ls -la\n"), "ls -la");
        assert_eq!(code_copy_text("a\r\n"), "a");
        assert_eq!(code_copy_text("a\n\nb\n\n"), "a\n\nb");
        assert_eq!(code_copy_text("  indented\n"), "  indented");
        assert_eq!(code_copy_text(""), "");
        assert_eq!(code_copy_text("\n"), "");
    }

    #[test]
    fn code_copy_ids_differ_per_row_and_code() {
        assert_ne!(code_copy_id("a", "x"), code_copy_id("b", "x"));
        assert_ne!(code_copy_id("a", "x"), code_copy_id("a", "y"));
        assert_eq!(code_copy_id("a", "x"), code_copy_id("a", "x"));
        assert_ne!(code_copy_id("a", "bx"), code_copy_id("ab", "x"));
    }

    use super::*;
    use crate::chat::{AssistantMsg, Notice, NoticeKind, ThinkingMsg, ToolResult, UserMsg};

    fn user(key: &str) -> ChatItem {
        ChatItem::User(UserMsg { key: key.into(), text: key.into(), images: vec![], ts_ms: None })
    }
    fn asst(key: &str, text: &str) -> ChatItem {
        ChatItem::Assistant(AssistantMsg { key: key.into(), markdown: text.into(), model: None, ts_ms: None })
    }
    fn think(key: &str) -> ChatItem {
        ChatItem::Thinking(ThinkingMsg { key: key.into(), text: "t".into() })
    }
    fn tool(key: &str, result: Option<ToolResult>) -> ToolCall {
        ToolCall {
            key: key.into(),
            name: "Bash".into(),
            summary: String::new(),
            detail: ToolDetail::Other { input_pretty: String::new() },
            result,
        }
    }
    fn notice(key: &str) -> ChatItem {
        ChatItem::Notice(Notice { key: key.into(), kind: NoticeKind::Interrupted, text: String::new() })
    }

    #[test]
    fn thumbnails_scale_down_only() {
        assert_eq!(fit_width(Some((1000, 500)), 240.), (240., 120.));
        assert_eq!(fit_width(Some((100, 50)), 240.), (100., 50.));
        assert_eq!(fit_width(Some((0, 50)), 240.), (240., 240.));
        assert_eq!(fit_width(None, 240.), (240., 240.));
        assert_eq!(fit_width(Some((4000, 1)), 240.).1, 1.);
    }

    #[test]
    fn rows_open_by_default_when_expanding_all() {
        assert!(!is_open(false, false));
        assert!(is_open(false, true));
        assert!(is_open(true, false));
        assert!(!is_open(true, true));
    }

    #[test]
    fn results_are_clipped_unless_expanded() {
        assert_eq!(result_clip(false, false), Some(RESULT_LINES));
        assert_eq!(result_clip(false, true), None);
        assert_eq!(result_clip(true, false), None);
        assert_eq!(result_clip(true, true), None);
    }

    #[test]
    fn turn_starts_marks_first_agent_row_after_user() {
        let items = vec![
            user("u1"),
            think("t1"),
            asst("a1", "x"),
            ChatItem::Tool(tool("k1", None)),
            user("u2"),
            ChatItem::Tool(tool("k2", None)),
            asst("a2", "y"),
        ];
        assert_eq!(turn_starts(&items), vec![false, true, false, false, false, true, false]);
    }

    #[test]
    fn turn_starts_without_leading_user_and_with_notices() {
        let items = vec![notice("n"), asst("a1", "x"), notice("n2"), asst("a2", "y")];
        assert_eq!(turn_starts(&items), vec![false, true, false, false]);
        assert!(turn_starts(&[]).is_empty());
    }

    #[test]
    fn tool_icons_by_kind() {
        let d = |detail| tool_icon(&detail);
        assert_eq!(d(ToolDetail::Bash { command: String::new(), description: None }), Ic::Terminal);
        assert_eq!(d(ToolDetail::Edit { path: String::new(), diff: vec![] }), Ic::FilePen);
        assert_eq!(d(ToolDetail::Write { path: String::new(), lines: 0 }), Ic::FilePlus);
        assert_eq!(d(ToolDetail::Read { path: String::new() }), Ic::FileText);
        assert_eq!(d(ToolDetail::Search { pattern: String::new(), path: None }), Ic::Search);
        assert_eq!(d(ToolDetail::Todo(vec![])), Ic::ListTodo);
        assert_eq!(
            d(ToolDetail::Task { agent_type: None, description: String::new(), prompt: String::new() }),
            Ic::Bot
        );
        assert_eq!(d(ToolDetail::Web { target: String::new() }), Ic::Globe);
        assert_eq!(d(ToolDetail::Question(vec![])), Ic::CircleQuestionMark);
        assert_eq!(d(ToolDetail::Other { input_pretty: String::new() }), Ic::Wrench);
    }

    #[test]
    fn chat_icons_are_embedded_assets() {
        use crate::assets::AppAssets;
        use gpui_kit::AssetSource as _;
        let details = [
            ToolDetail::Bash { command: String::new(), description: None },
            ToolDetail::Edit { path: String::new(), diff: vec![] },
            ToolDetail::Write { path: String::new(), lines: 0 },
            ToolDetail::Read { path: String::new() },
            ToolDetail::Search { pattern: String::new(), path: None },
            ToolDetail::Todo(vec![]),
            ToolDetail::Task { agent_type: None, description: String::new(), prompt: String::new() },
            ToolDetail::Web { target: String::new() },
            ToolDetail::Question(vec![]),
            ToolDetail::Other { input_pretty: String::new() },
        ];
        let mut icons: Vec<Ic> = details.iter().map(tool_icon).collect();
        // Icons used directly by the chat pane renderers.
        icons.extend([
            Ic::ChevronDown, Ic::ChevronRight, Ic::LoaderCircle, Ic::Check, Ic::CircleX, Ic::ArrowUp,
            Ic::ArrowDown, Ic::SquareTerminal, Ic::Paperclip, Ic::Close, Ic::File,
        ]);
        for icon in icons {
            let path = icon.path();
            let svg = AppAssets.load(&path).unwrap().unwrap_or_else(|| panic!("{path} is not embedded"));
            assert!(!svg.is_empty(), "{path}");
        }
    }

    #[test]
    fn tool_status_mapping() {
        let pending = tool("k", None);
        assert_eq!(tool_status(&pending, Some(AgentState::Working)), ToolStatus::Running);
        assert_eq!(tool_status(&pending, Some(AgentState::Waiting)), ToolStatus::NeedsApproval);
        assert_eq!(tool_status(&pending, Some(AgentState::Done)), ToolStatus::Stalled);
        assert_eq!(tool_status(&pending, Some(AgentState::Idle)), ToolStatus::Stalled);
        assert_eq!(tool_status(&pending, None), ToolStatus::Stalled);
        let ok = tool("k", Some(ToolResult { text: String::new(), is_error: false, images: vec![] }));
        let err = tool("k", Some(ToolResult { text: String::new(), is_error: true, images: vec![] }));
        // A result wins over the agent state.
        assert_eq!(tool_status(&ok, Some(AgentState::Working)), ToolStatus::Ok);
        assert_eq!(tool_status(&err, Some(AgentState::Waiting)), ToolStatus::Error);
    }

    #[test]
    fn result_is_clipped_to_twenty_lines() {
        let text = (1..=30).map(|n| n.to_string()).collect::<Vec<_>>().join("\n");
        let clipped = clip_result(&text, false);
        assert_eq!(clipped.text.lines().count(), RESULT_LINES);
        assert_eq!(clipped.text.lines().last(), Some("20"));
        assert_eq!((clipped.hidden, clipped.total), (10, 30));
        assert!(clipped.collapsible());
        let full = clip_result(&text, true);
        assert_eq!(full.text, text);
        assert_eq!(full.hidden, 0);
        assert!(full.collapsible());
    }

    #[test]
    fn short_results_are_untouched() {
        let text = (1..=20).map(|n| n.to_string()).collect::<Vec<_>>().join("\n");
        let clipped = clip_result(&text, false);
        assert_eq!(clipped.text, text);
        assert!(!clipped.collapsible());
        assert_eq!(clip_result("", false), ClippedResult { text: String::new(), hidden: 0, total: 0 });
    }

    #[test]
    fn todo_glyphs() {
        let pending = todo_style(TodoStatus::Pending);
        let doing = todo_style(TodoStatus::InProgress);
        let done = todo_style(TodoStatus::Done);
        assert_eq!((pending.glyph, doing.glyph, done.glyph), ("\u{2610}", "\u{25D0}", "\u{2611}"));
        assert!(doing.bold && !pending.bold && !done.bold);
        assert!(done.strike && done.muted && !pending.strike && !doing.strike);
    }

    #[test]
    fn user_text_keeps_line_breaks() {
        assert_eq!(user_markdown("a\nb\r\nc\n"), "a  \nb  \nc");
        assert_eq!(user_markdown("one"), "one");
    }

    #[test]
    fn jump_button_only_when_not_following() {
        assert!(show_jump(false, 3));
        assert!(!show_jump(true, 3));
        assert!(!show_jump(false, 0));
    }

    #[test]
    fn diff_detects_append_change_and_identity() {
        let a = vec![user("u"), asst("a", "x")];
        assert_eq!(diff_items(&a, &a), None);
        // Append.
        let b = vec![user("u"), asst("a", "x"), asst("b", "y")];
        assert_eq!(diff_items(&a, &b), Some(Splice { start: 2, old_len: 0, new_len: 1 }));
        // Last item grew (merged assistant text).
        let c = vec![user("u"), asst("a", "xx")];
        assert_eq!(diff_items(&a, &c), Some(Splice { start: 1, old_len: 1, new_len: 1 }));
        // Tool got its result and a new item followed.
        let t1 = vec![user("u"), ChatItem::Tool(tool("k", None))];
        let t2 = vec![
            user("u"),
            ChatItem::Tool(tool("k", Some(ToolResult { text: "r".into(), is_error: false, images: vec![] }))),
            asst("a", "x"),
        ];
        assert_eq!(diff_items(&t1, &t2), Some(Splice { start: 1, old_len: 1, new_len: 2 }));
        // Head insertion (history truncated notice).
        let d = vec![notice("h"), user("u"), asst("a", "x")];
        assert_eq!(diff_items(&a, &d), Some(Splice { start: 0, old_len: 0, new_len: 1 }));
        // Everything replaced and shrink to empty / grow from empty.
        let e = vec![user("z")];
        assert_eq!(diff_items(&a, &e), Some(Splice { start: 0, old_len: 2, new_len: 1 }));
        assert_eq!(diff_items(&a, &[]), Some(Splice { start: 0, old_len: 2, new_len: 0 }));
        assert_eq!(diff_items(&[], &a), Some(Splice { start: 0, old_len: 0, new_len: 2 }));
        assert_eq!(diff_items(&[], &[]), None);
    }

    #[test]
    fn diff_splice_reproduces_new_length() {
        let old = vec![user("a"), asst("b", "1"), asst("c", "2"), user("d")];
        let new = vec![user("a"), asst("b", "1"), asst("c", "22"), asst("e", "3"), user("d")];
        let s = diff_items(&old, &new).unwrap();
        assert_eq!(old.len() - s.old_len + s.new_len, new.len());
    }

    #[test]
    fn stale_hint_is_ignored_for_a_new_session() {
        let hint = Path::new("/p/old-session.jsonl");
        assert_eq!(usable_hint(Some(hint), Some("old-session")), Some(hint));
        assert_eq!(usable_hint(Some(hint), Some("new-session")), None);
        assert_eq!(usable_hint(Some(hint), None), Some(hint));
        assert_eq!(usable_hint(Some(hint), Some("  ")), Some(hint));
        assert_eq!(usable_hint(None, Some("x")), None);
    }

    #[test]
    fn reader_plan_on_session_change() {
        let p = |s: &str| PathBuf::from(s);
        let cur = Some((Path::new("/a.jsonl"), Some("a")));
        // Same file: keep.
        assert_eq!(plan_reader(cur, Some("a"), Some(p("/a.jsonl"))), ReaderPlan::Keep);
        // New session with its file: reopen.
        assert_eq!(plan_reader(cur, Some("b"), Some(p("/b.jsonl"))), ReaderPlan::Reopen(p("/b.jsonl")));
        // New session, file not written yet: forget the old conversation.
        assert_eq!(plan_reader(cur, Some("b"), None), ReaderPlan::Drop);
        // Same session, file vanished: keep what we have.
        assert_eq!(plan_reader(cur, Some("a"), None), ReaderPlan::Keep);
        // No reader yet.
        assert_eq!(plan_reader(None, Some("a"), Some(p("/a.jsonl"))), ReaderPlan::Reopen(p("/a.jsonl")));
        assert_eq!(plan_reader(None, Some("a"), None), ReaderPlan::Keep);
        // Session id appeared after a hint-only open of the same file: no reopen.
        let hinted = Some((Path::new("/a.jsonl"), None));
        assert_eq!(plan_reader(hinted, Some("a"), Some(p("/a.jsonl"))), ReaderPlan::Keep);
    }
}

/// Icon of a system row.
pub fn system_icon(kind: crate::chat::SystemKind, status: Option<&str>) -> Ic {
    use crate::chat::{SystemKind, status_ok};
    match kind {
        SystemKind::AgentMessage => Ic::Bot,
        SystemKind::TaskNotification => match status.and_then(status_ok) {
            Some(false) => Ic::CircleX,
            _ => Ic::CircleCheck,
        },
        SystemKind::Other => Ic::MessageSquare,
    }
}

/// Header line of a markdown command output: its first non-empty line without `#` marks.
pub fn markdown_title(text: &str) -> String {
    text.lines()
        .map(|l| l.trim().trim_start_matches('#').trim())
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// The localized one-line title of a system row.
pub fn system_title(lang: Language, title: &SystemTitle) -> String {
    match title {
        SystemTitle::Task { summary, status } => {
            let head = summary.as_deref().unwrap_or_else(|| tr(lang, Tr::ChatTaskDone));
            match status {
                Some(status) => format!("{head} ({status})"),
                None => head.to_owned(),
            }
        }
        SystemTitle::Agent { name } => {
            format!("{} {}", tr(lang, Tr::ChatAgentMessageFrom), name.as_deref().unwrap_or_else(|| tr(lang, Tr::ChatAgentFallback)))
        }
        SystemTitle::UnknownCommand(cmd) => tr(lang, Tr::ChatUnknownCommand).replace("{cmd}", cmd),
        SystemTitle::Other => tr(lang, Tr::ChatSystemMessage).to_owned(),
    }
}

#[cfg(test)]
mod system_tests {
    use super::*;
    use crate::chat::{SystemKind, SystemMsg};

    #[test]
    fn markdown_title_is_the_first_heading() {
        assert_eq!(markdown_title("## Context Usage\n\n| a |"), "Context Usage");
        assert_eq!(markdown_title("\n\n plain \nmore"), "plain");
        assert_eq!(markdown_title(""), "");
        assert_eq!(markdown_title("###"), "");
    }

    #[test]
    fn system_titles_are_localized() {
        let task = |s: Option<&str>, st: Option<&str>| SystemTitle::Task { summary: s.map(Into::into), status: st.map(Into::into) };
        assert_eq!(system_title(Language::En, &task(Some("Build"), Some("completed"))), "Build (completed)");
        assert_eq!(system_title(Language::En, &task(Some("Build"), None)), "Build");
        assert_eq!(system_title(Language::En, &task(None, Some("failed"))), "Background task finished (failed)");
        assert_eq!(system_title(Language::Uk, &task(None, None)), "Фонова задача завершилась");
        let agent = |n: Option<&str>| SystemTitle::Agent { name: n.map(Into::into) };
        assert_eq!(system_title(Language::En, &agent(Some("reviewer"))), "Message from reviewer");
        assert_eq!(system_title(Language::Uk, &agent(Some("reviewer"))), "Повідомлення від reviewer");
        assert_eq!(system_title(Language::Uk, &agent(None)), "Повідомлення від агента");
        assert_eq!(system_title(Language::Uk, &SystemTitle::UnknownCommand("/x".into())), "Невідома команда: /x");
        assert_eq!(system_title(Language::Ru, &SystemTitle::UnknownCommand("/x".into())), "Неизвестная команда: /x");
        assert_eq!(system_title(Language::En, &SystemTitle::Other), "System message");
    }

    #[test]
    fn system_rows_never_start_a_turn_and_do_not_reset_it() {
        let sys = ChatItem::System(SystemMsg {
            key: "s".into(),
            kind: SystemKind::Other,
            title: SystemTitle::Other,
            body: String::new(),
            status: None,
            ts_ms: None,
        });
        let items = vec![sys.clone(), ChatItem::Thinking(crate::chat::ThinkingMsg { key: "k".into(), text: "t".into() })];
        assert_eq!(turn_starts(&items), vec![false, true]);
    }

    #[test]
    fn system_icons_follow_kind_and_status() {
        assert_eq!(system_icon(SystemKind::AgentMessage, None), Ic::Bot);
        assert_eq!(system_icon(SystemKind::TaskNotification, Some("completed")), Ic::CircleCheck);
        assert_eq!(system_icon(SystemKind::TaskNotification, Some("failed")), Ic::CircleX);
        assert_eq!(system_icon(SystemKind::TaskNotification, Some("killed")), Ic::CircleX);
        assert_eq!(system_icon(SystemKind::TaskNotification, None), Ic::CircleCheck);
        assert_eq!(system_icon(SystemKind::Other, None), Ic::MessageSquare);
    }
}
