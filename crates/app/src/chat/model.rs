//! Chat view data model.

use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Default)]
pub(crate) struct Transcript {
    pub items: Vec<ChatItem>,
    pub session_id: Option<String>,
    pub cwd: Option<PathBuf>,
    pub model: Option<String>,
    pub truncated_head: bool,
}

impl Transcript {
    /// The last tool call when it still has no result (the UI shows a permission card for it).
    pub fn last_pending_tool(&self) -> Option<&ToolCall> {
        self.items.iter().rev().find_map(|item| match item {
            ChatItem::Tool(t) => Some(t),
            _ => None,
        }).filter(|t| t.pending())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ChatItem {
    User(UserMsg),
    Assistant(AssistantMsg),
    Thinking(ThinkingMsg),
    Tool(ToolCall),
    Notice(Notice),
    /// A message the harness injected into the conversation (task notice, other agent).
    System(SystemMsg),
}

impl ChatItem {
    /// Stable unique id for list rows.
    #[allow(dead_code)] // data-layer API, covered by tests
    pub fn key(&self) -> &str {
        match self {
            ChatItem::User(m) => &m.key,
            ChatItem::Assistant(m) => &m.key,
            ChatItem::Thinking(m) => &m.key,
            ChatItem::Tool(m) => &m.key,
            ChatItem::Notice(m) => &m.key,
            ChatItem::System(m) => &m.key,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UserMsg {
    pub key: String,
    pub text: String,
    pub images: Vec<ChatImage>,
    pub ts_ms: Option<u64>,
}

/// An image shown in the chat.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ChatImage {
    /// Decoded from a base64 block of the transcript.
    Data { media_type: String, bytes: Arc<[u8]> },
    /// A file on disk (existence is checked when it is rendered).
    Path(PathBuf),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AssistantMsg {
    pub key: String,
    pub markdown: String,
    pub model: Option<String>,
    pub ts_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ThinkingMsg {
    pub key: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ToolCall {
    /// The `tool_use` id.
    pub key: String,
    pub name: String,
    /// One line, at most 160 chars.
    pub summary: String,
    pub detail: ToolDetail,
    pub result: Option<ToolResult>,
}

impl ToolCall {
    /// No result yet.
    pub fn pending(&self) -> bool {
        self.result.is_none()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ToolDetail {
    Bash { command: String, description: Option<String> },
    /// Edit and MultiEdit.
    Edit { path: String, diff: Vec<DiffLine> },
    Write { path: String, lines: usize },
    Read { path: String },
    /// Grep, Glob.
    Search { pattern: String, path: Option<String> },
    /// TodoWrite.
    Todo(Vec<TodoItem>),
    /// Task / Agent.
    Task { agent_type: Option<String>, description: String, prompt: String },
    /// WebFetch url / WebSearch query.
    Web { target: String },
    /// AskUserQuestion.
    Question(Vec<Question>),
    /// Pretty JSON of the input, capped at 4000 chars.
    Other { input_pretty: String },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Question {
    pub header: Option<String>,
    pub question: String,
    pub options: Vec<QuestionOption>,
    pub multi_select: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct QuestionOption {
    pub label: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DiffLine {
    pub kind: DiffKind,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DiffKind {
    Add,
    Del,
    Ctx,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TodoItem {
    pub text: String,
    pub status: TodoStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TodoStatus {
    Pending,
    InProgress,
    Done,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ToolResult {
    /// Capped at 20_000 chars; a cut result ends with a "…" line.
    pub text: String,
    pub is_error: bool,
    pub images: Vec<ChatImage>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Notice {
    pub key: String,
    pub kind: NoticeKind,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoticeKind {
    SlashCommand,
    CommandOutput,
    Interrupted,
    Compacted,
    Error,
    HistoryTruncated,
    /// Output of a command that is markdown (the `/context` usage table).
    CommandMarkdown,
}

/// A message that is in the conversation but was not typed by the user.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SystemMsg {
    pub key: String,
    pub kind: SystemKind,
    /// Structured; the localized one-line title is built at render time.
    pub title: SystemTitle,
    /// Readable text without markup tags; may be empty.
    pub body: String,
    /// Task status (`completed`, `failed`, `killed`, ...) of a task notification.
    pub status: Option<String>,
    pub ts_ms: Option<u64>,
}

/// What a system row is about; the UI turns it into a localized one-line title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SystemTitle {
    /// A finished background task: its summary and status, when the record had them.
    Task { summary: Option<String>, status: Option<String> },
    /// A message from another agent session; `None` when it did not say who.
    Agent { name: Option<String> },
    /// `Unknown command: /x` (the name includes the slash).
    UnknownCommand(String),
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SystemKind {
    /// A background task or subagent finished.
    TaskNotification,
    /// A message from another agent session.
    AgentMessage,
    Other,
}

/// Whether a task status means success (`Some(true)`), failure (`Some(false)`) or is unknown.
pub(crate) fn status_ok(status: &str) -> Option<bool> {
    match status.trim().to_ascii_lowercase().as_str() {
        "completed" | "complete" | "done" | "success" | "succeeded" => Some(true),
        "failed" | "error" | "killed" | "cancelled" | "canceled" | "stopped" | "timeout" => Some(false),
        _ => None,
    }
}
